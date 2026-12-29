//! Concrete host runtime implementations backing pure `impromptu_core::pkg`,
//! `impromptu_core::protocol`, and `impromptu_core::tool` contracts (`specs/packages.md` §§2.1,
//! 2.4, 2.7, 2.8, 3.5, 7.3 `W4.1a`).
//!
//! Kept free of `packages/*` crate imports so `imp/src/runtime/` stays compatible
//! with strict zero-package boot (`INV-PKG-03`), and free of legacy `core`
//! child/config/watch/stack I/O imports ahead of `W4.1b`.

pub mod child_spawner;
pub mod config_provider;
pub mod exec_plugins;
pub mod fs_io;
pub mod inbox_binder;
pub mod markdown_protocol;
pub mod plugin_fs;
pub mod stack;
pub mod watch;

pub use child_spawner::{
    is_die_with_parent_enabled, is_sensitive_env_var, run_command_pgid, scrub_child_env,
    scrub_std_child_env, should_scrub_env_var, spawn_signal_shutdown, wait_shutdown_signal,
    ChildProcessGroup, CommandRunOutcome, HostChildHandle, HostChildSpawner,
};
pub use config_provider::{
    current_spawn_lineage, default_config_path, default_state_dir, resolve_runtime_paths,
    write_file_atomic, write_file_atomic_mode, FsConfigProvider,
};
pub use exec_plugins::{filter_mounted_with_config, HostExecPlugins};
pub use fs_io::{
    fold_lex_path, is_bundle_default_config_path, is_child_agent_process, load_config_json,
    merge_config_overlay, normalize_physical_path, resolve_config_path, resolve_path,
    resolve_path_with_roots, resolve_symlink_target, save_config_json, sibling_db_path_for_store,
    traces_db_path_for_store, try_load_config, try_load_config_section,
};
pub use inbox_binder::{
    format_channel_topic, format_events_sse_path, is_valid_channel_id, is_valid_protocol_namespace,
    store_event_to_protocol_event, validate_protocol_actions, ActionDispatchReport, BindOptions,
    BoundProtocol, EpochPromptPrefix, InboxBinder, InboxDelivery, ProtocolActionDispatcher,
    RejectedAction, RouteOutcome, ScopedAction, SubscriptionTopic, MAX_CHANNEL_ID_LEN,
    MAX_DIRECT_INBOX_FANOUT, MAX_TOPIC_LEN,
};
pub use markdown_protocol::{MarkdownProtocol, PROTOCOL_SNAPSHOT_ID_PREFIX};
pub use watch::{
    combine_stat_keys, file_stat_key, ConfigWatch, FileStatKey, WatchEvent, DEFAULT_WATCH_DEBOUNCE,
};

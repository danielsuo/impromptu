//! Read-only inspection and dry-run diagnostics for plugins, hooks, tools, RPCs, and config.

mod build;
mod dry_run;
mod types;

pub use build::{
    build_runtime_inspection, match_hooks_for_event, method_inspect_from_spec,
    tool_inspect_from_func,
};
pub use dry_run::{build_config_provenance, dry_run_rpc, dry_run_tool};
pub use types::*;

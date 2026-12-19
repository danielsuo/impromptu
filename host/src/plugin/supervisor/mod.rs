//! Process supervision over `process_wrap` (`ChildProcessGroup`) and `core::rpc` (`RpcPeer`).

mod child;
mod command;
mod emit;
mod host_reg;

pub use child::PluginChildHandle;
pub use command::{resolve_bare_plugin_exe, PLUGIN_BIN_DIR_ENV};
pub use emit::{ActiveStateGuard, ActiveStateSlot};

pub(crate) use child::DeltaCursor;
pub(crate) use command::{oneshot_sem, run_oneshot_command};
pub(crate) use emit::{
    apply_callback_result_scoped, dispatch_validated_emit_targets, validate_emit_allowed,
    validate_emit_msg, validate_patch_namespace, validate_state_keys, validate_state_keys_for_spec,
    EmitInbox, ModelCompleteArgs,
};
pub(crate) use host_reg::HostBridges;

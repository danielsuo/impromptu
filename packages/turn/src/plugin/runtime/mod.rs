//! Runtime registration of external plugin skills, tool proxies, callbacks, and event ingress.

mod callback_reg;
mod child;
mod state_view;
mod stream;
mod tool_proxy;

pub use callback_reg::PluginProxy;
pub use state_view::{build_callback_event_params, StateDeltaCursor};
pub use stream::drain_model_stream;

pub(crate) use callback_reg::register_callback;
pub(crate) use stream::{
    extend_state_array, inject_bundled_skills, register_lazy_skill_hook,
};
pub(crate) use tool_proxy::{
    register_tool_proxy, ContextToolBridge, EventEnvelope, ToolCallEnvelope,
};

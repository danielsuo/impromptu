//! Pure catalog, model-option, quota, and usage wire types + JSON Schemas shared across
//! `core::agent` and peer `packages/*` (`models`, `gemini`, `telemetry`, `swarm`, and OOP
//! provider/harness adapters).

pub mod catalog;
pub mod quota_contract;
pub mod quota_window;
pub mod usage;
pub mod virtual_model;

pub use catalog::*;
pub use quota_contract::*;
pub use quota_window::{slot_windows_serde, QuotaWindow, DEFAULT_USAGE_WINDOW_MS};
pub use usage::*;
pub use virtual_model::*;

/// Tag applied alongside `"state"` on shared `quota.mark.*` and `quota.cleared.*` state nodes so
/// cross-agent quota readers query only quota state instead of scanning all `state` rows.
pub const TAG_QUOTA_STATE: &str = "quota_state";

/// Emits a JSON Schema object for any [`crate::agent::models_wire`] type (for OOP / non-Rust plugins).
pub fn wire_schema_for<T: schemars::JsonSchema>() -> serde_json::Value {
    crate::rpc::schema_for::<T>()
}

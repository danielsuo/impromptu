//! Pure catalog, model-option, quota, and usage wire types + JSON Schemas shared across L1
//! `impromptu_models` and peer L2/L3 plugins (`plugins/gemini`, `plugins/telemetry`,
//! `plugins/swarm`, downstream model/harness providers, and non-Rust OOP plugins).
//!
//! Leaf plugins MUST import only `impromptu_models::wire::*` (zero coupling to internal router,
//! policy, advisor, or Store ORM helpers).

pub mod catalog;
pub mod quota_contract;
pub mod quota_window;
pub mod usage;

pub use catalog::*;
pub use quota_contract::*;
pub use quota_window::{slot_windows_serde, QuotaWindow, DEFAULT_USAGE_WINDOW_MS};
pub use usage::*;

/// Emits a JSON Schema object for any [`impromptu_models::wire`] type (for OOP / non-Rust plugins).
pub fn wire_schema_for<T: schemars::JsonSchema>() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(T))
        .unwrap_or_else(|_| serde_json::json!({ "type": "object" }))
}

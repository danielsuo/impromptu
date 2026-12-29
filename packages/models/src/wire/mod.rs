//! Pure catalog, model-option, quota, and usage wire types + JSON Schemas shared across L1
//! `impromptu_models` and peer L2/L3 plugins, re-exported from canonical
//! [`impromptu_core::agent::models_wire`].
//!
//! Leaf plugins MUST import only `impromptu_models::wire::*` (zero coupling to internal router,
//! policy, advisor, or Store ORM helpers).

pub mod catalog;
pub mod quota_contract;
pub mod quota_window;
pub mod usage;

pub use catalog::*;
pub use impromptu_core::agent::models_wire::{wire_schema_for, TAG_QUOTA_STATE};
pub use quota_contract::*;
pub use quota_window::{slot_windows_serde, QuotaWindow, DEFAULT_USAGE_WINDOW_MS};
pub use usage::*;

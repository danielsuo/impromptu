//! Shared mutable active-model override slot for runtime model failover.

use std::sync::Arc;

/// Shared mutable active-model override slot used to propagate runtime model failover (such as
/// in-process or out-of-process `QuotaGuard` updating `state["quota.budget"].active_model` /
/// `state["model_hint"].model`) directly to model routers (`OopModelRouter` / `ModelRouter`).
#[derive(Debug, Clone, Default)]
pub struct ActiveModelSlot(Arc<std::sync::RwLock<Option<String>>>);

impl ActiveModelSlot {
    pub fn new(initial: Option<String>) -> Self {
        Self(Arc::new(std::sync::RwLock::new(
            initial.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        )))
    }

    pub fn get(&self) -> Option<String> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone().filter(|s| !s.is_empty())
    }

    pub fn set(&self, model: Option<String>) {
        let norm = model.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = norm;
    }
}

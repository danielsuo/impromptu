//! Pure-data `[contracts] agent_runtime = 1` wire types and JSON Schema export
//! (`impromptu_agents::wire`) re-exported from canonical [`impromptu_core::agent::wire`].

use serde_json::{Map, Value};

pub use impromptu_core::agent::wire::*;

pub(crate) fn is_false(b: &bool) -> bool {
    !*b
}

pub(crate) fn empty_obj() -> Value {
    Value::Object(Map::new())
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};
    use std::any::TypeId;

    #[test]
    fn cross_crate_core_agent_single_type_parity() {
        assert_eq!(
            TypeId::of::<impromptu_core::agent::model::TokenJob>(),
            TypeId::of::<impromptu_core::agent::models_wire::TokenJob>()
        );
        assert_eq!(
            TypeId::of::<impromptu_core::agent::model::TokenJob>(),
            TypeId::of::<crate::wire::TokenJob>()
        );
        assert_eq!(
            TypeId::of::<impromptu_core::agent::models_wire::QuotaProfile>(),
            TypeId::of::<crate::wire::QuotaProfile>()
        );
        assert_eq!(
            TypeId::of::<impromptu_core::agent::models_wire::QuotaSnapshot>(),
            TypeId::of::<crate::wire::QuotaSnapshot>()
        );

        let mut h = Sha256::new();
        h.update(b"impromptu:agent_usage_event:v1:");
        h.update(b"dedup-1");
        let expected = format!("uev-{}", hex::encode(&h.finalize()[..12]));
        assert_eq!(crate::wire::AgentUsageEvent::compute_id("dedup-1"), expected);
    }
}

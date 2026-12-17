use super::{ContractCheckReport, ContractFindingKind, ContractSeverity};
use std::collections::BTreeSet;

fn schema_types(s: &serde_json::Value) -> Vec<&str> {
    match s.get("type") {
        Some(serde_json::Value::String(t)) => vec![t.as_str()],
        Some(serde_json::Value::Array(arr)) => {
            arr.iter().filter_map(serde_json::Value::as_str).collect()
        }
        _ => Vec::new(),
    }
}

fn type_covered(p_ty: &str, c_types: &[&str]) -> bool {
    c_types
        .iter()
        .any(|&ct| ct == p_ty || (p_ty == "integer" && ct == "number"))
}

fn json_schema_incompatibility_at(
    producer: &serde_json::Value,
    consumer: &serde_json::Value,
    path: &str,
) -> Option<String> {
    let p_types = schema_types(producer);
    let c_types = schema_types(consumer);
    if !p_types.is_empty() && !c_types.is_empty() {
        for pt in &p_types {
            if !type_covered(pt, &c_types) {
                let loc = if path.is_empty() { "payload".to_string() } else { format!("field '{path}'") };
                return Some(format!(
                    "{loc} producer emits type '{pt}' incompatible with consumer expected [{}]",
                    c_types.join(", ")
                ));
            }
        }
    }
    if let (Some(p_enum), Some(c_enum)) = (
        producer.get("enum").and_then(serde_json::Value::as_array),
        consumer.get("enum").and_then(serde_json::Value::as_array),
    ) {
        if let Some(bad) = p_enum.iter().find(|v| !c_enum.contains(v)) {
            let loc = if path.is_empty() { "payload".to_string() } else { format!("field '{path}'") };
            return Some(format!("{loc} producer enum value {bad} not accepted by consumer enum"));
        }
    }
    let p_props = producer.get("properties").and_then(serde_json::Value::as_object);
    let p_req: BTreeSet<&str> = producer
        .get("required")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flat_map(|a| a.iter().filter_map(serde_json::Value::as_str))
        .collect();
    let p_closed = producer.get("additionalProperties") == Some(&serde_json::Value::Bool(false));
    if let Some(c_req) = consumer.get("required").and_then(serde_json::Value::as_array) {
        for req in c_req.iter().filter_map(serde_json::Value::as_str) {
            let sub = if path.is_empty() { req.to_string() } else { format!("{path}.{req}") };
            let in_p_props = p_props.is_some_and(|m| m.contains_key(req));
            if let Some(props) = p_props {
                if !in_p_props && (p_closed || !props.is_empty()) {
                    return Some(format!(
                        "consumer requires field '{sub}' missing from producer properties"
                    ));
                }
                if in_p_props && !p_req.is_empty() && !p_req.contains(req) {
                    return Some(format!(
                        "consumer requires field '{sub}' which is optional in producer schema"
                    ));
                }
            } else if p_closed {
                return Some(format!(
                    "consumer requires field '{sub}' disallowed by producer additionalProperties=false"
                ));
            }
        }
    }
    if let (Some(pp), Some(cp)) = (
        p_props,
        consumer.get("properties").and_then(serde_json::Value::as_object),
    ) {
        for (k, c_sub) in cp {
            if let Some(p_sub) = pp.get(k) {
                let sub = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
                if let Some(err) = json_schema_incompatibility_at(p_sub, c_sub, &sub) {
                    return Some(err);
                }
            }
        }
    }
    None
}

pub(super) fn json_schema_incompatibility(
    producer: &serde_json::Value,
    consumer: &serde_json::Value,
) -> Option<String> {
    json_schema_incompatibility_at(producer, consumer, "")
}

pub(super) fn format_plugin_func(plugin: &str, func: Option<&str>) -> String {
    match func {
        Some(f) if !f.is_empty() && f != plugin => format!("plugin '{plugin}' (func '{f}')"),
        _ => format!("plugin '{plugin}'"),
    }
}

/// Canonical 6-check rollup bucket for `imp plugin check` and the Plugin Graph
/// Contract Health Strip.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ContractCheckSummary {
    pub id: String,
    pub label: String,
    pub errors: usize,
    pub warnings: usize,
    pub passed: bool,
}

impl ContractCheckReport {
    /// Summarizes findings into the 6 canonical contract health checks.
    pub fn check_summaries(&self) -> Vec<ContractCheckSummary> {
        const BUCKETS: [(&str, &str); 6] = [
            ("duplicate_owner", "Duplicate Owners"),
            ("missing_requires", "Requires & Schemes"),
            ("dangling_on", "Dangling Listeners"),
            ("orphan_emit", "Orphan Emitters"),
            ("state_keys", "State Keys"),
            ("schema_mismatch", "Event Schemas"),
        ];
        let bucket_idx = |k: ContractFindingKind| -> usize {
            match k {
                ContractFindingKind::DuplicateOwner
                | ContractFindingKind::UnownedTable
                | ContractFindingKind::InvalidContract => 0,
                ContractFindingKind::MissingRequires => 1,
                ContractFindingKind::DanglingOn => 2,
                ContractFindingKind::OrphanEmit => 3,
                ContractFindingKind::DanglingStateKey
                | ContractFindingKind::OrphanStateKey
                | ContractFindingKind::IncompleteStatePair => 4,
                ContractFindingKind::SchemaMismatch => 5,
            }
        };
        let mut counts = [(0usize, 0usize); 6];
        for f in &self.findings {
            let slot = &mut counts[bucket_idx(f.kind)];
            match f.severity {
                ContractSeverity::Error => slot.0 += 1,
                ContractSeverity::Warning => slot.1 += 1,
            }
        }
        BUCKETS
            .into_iter()
            .enumerate()
            .map(|(i, (id, label))| {
                let (errors, warnings) = counts[i];
                ContractCheckSummary {
                    id: id.to_string(),
                    label: label.to_string(),
                    errors,
                    warnings,
                    passed: errors == 0 && warnings == 0,
                }
            })
            .collect()
    }
}



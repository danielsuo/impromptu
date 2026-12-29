//! Pure event-kernel and Agentic Calculus primitive data types for `impromptu_core`.

use crate::{is_zero_i32, Context, Extensions};
use schemars::JsonSchema;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Event {
    pub kind: String,
    pub payload: Value,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub priority: i32,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub meta: Value,
}

impl Event {
    pub fn new(kind: impl Into<String>, payload: Value) -> Self { Self { kind: kind.into(), payload, priority: 0, meta: Value::Null } }
    pub fn with_priority(mut self, priority: i32) -> Self { self.priority = priority; self }
    pub fn with_meta(mut self, meta: Value) -> Self { self.meta = meta; self }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Input {
    pub name: String,
    pub event: Event,
    pub seq: u64,
    #[serde(skip)]
    pub ctx: Option<Arc<Context>>,
    #[serde(skip)]
    pub cancel: CancellationToken,
}

impl fmt::Debug for Input {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Input({}:{}, seq={})", self.name, self.event.kind, self.seq)
    }
}

impl Input {
    pub fn new(name: impl Into<String>, event: Event, seq: u64) -> Self {
        Self { name: name.into(), event, seq, ctx: None, cancel: CancellationToken::new() }
    }
    pub fn with_ctx(mut self, ctx: Arc<Context>) -> Self {
        self.cancel = ctx.cancel.clone();
        self.ctx = Some(ctx);
        self
    }
    pub fn ctx(&self) -> Option<&Context> { self.ctx.as_deref() }
    pub fn kind(&self) -> &str { &self.event.kind }
    pub fn payload(&self) -> &Value { &self.event.payload }
    pub fn parse<T: DeserializeOwned>(&self) -> Result<T, String> {
        serde_json::from_value(self.event.payload.clone())
            .map_err(|e| format!("invalid {}: {e}", self.event.kind))
    }
}

/// [`crate::Func`] output; `state_patch` (`Some` upsert, `None` delete) commits before `emit`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Output {
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub value: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emit: Vec<Event>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub state_patch: BTreeMap<String, Option<Value>>,
    #[serde(skip)]
    pub extensions: Extensions,
}

impl PartialEq for Output {
    fn eq(&self, o: &Self) -> bool {
        (&self.value, &self.emit, &self.state_patch) == (&o.value, &o.emit, &o.state_patch)
            && self.extensions.is_empty()
            && o.extensions.is_empty()
    }
}

impl Output {
    pub fn text(text: impl Into<String>) -> Self { Self { value: Value::String(text.into()), ..Self::default() } }
    pub fn as_text(&self) -> Option<&str> { self.value.as_str() }
    pub fn into_text(self) -> Option<String> {
        match self.value {
            Value::String(s) => Some(s),
            _ => None,
        }
    }
    pub fn with_emit(mut self, event: Event) -> Self {
        self.emit.push(event);
        self
    }
    pub fn with_state_put(mut self, key: impl Into<String>, value: Value) -> Self {
        self.state_patch.insert(key.into(), Some(value));
        self
    }
    pub fn with_state_delete(mut self, key: impl Into<String>) -> Self {
        self.state_patch.insert(key.into(), None);
        self
    }
    pub fn with_ext<T: Send + Sync + 'static>(mut self, val: T) -> Self {
        self.extensions.insert(val);
        self
    }
}

/// Protocol-local agent identity minted by `Protocol::bind()` (never contains `:`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "String", into = "String")]
#[schemars(with = "String")]
pub struct AgentId(String);

impl AgentId {
    pub const MAX_LEN: usize = 128;

    pub fn new(id: impl Into<String>) -> Result<Self, String> {
        let id = id.into();
        if !Self::is_valid_str(&id) {
            return Err(format!(
                "invalid AgentId '{id}': expected 1..={} ASCII [A-Za-z0-9._-] starting with alphanumeric and containing no ':'",
                Self::MAX_LEN
            ));
        }
        Ok(Self(id))
    }

    pub fn is_valid_str(s: &str) -> bool {
        let bytes = s.as_bytes();
        !bytes.is_empty()
            && bytes.len() <= Self::MAX_LEN
            && bytes[0].is_ascii_alphanumeric()
            && bytes
                .iter()
                .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    }

    pub fn as_str(&self) -> &str { &self.0 }

    pub fn qualified(&self, namespace: &str) -> Result<String, String> {
        validate_namespace(namespace)?;
        Ok(format!("{namespace}:{}", self.0))
    }

    pub fn inbox_topic(&self, namespace: &str) -> Result<String, String> {
        validate_namespace(namespace)?;
        Ok(format!("inbox:{namespace}:{}", self.0))
    }
}

fn validate_namespace(namespace: &str) -> Result<(), String> {
    let bytes = namespace.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 64
        || !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(format!(
            "invalid protocol namespace '{namespace}': expected 1..=64 ASCII [A-Za-z0-9._-] without ':'"
        ));
    }
    Ok(())
}

impl fmt::Display for AgentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&self.0) }
}

impl AsRef<str> for AgentId {
    fn as_ref(&self) -> &str { &self.0 }
}

impl FromStr for AgentId {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> { Self::new(s) }
}

impl TryFrom<String> for AgentId {
    type Error = String;
    fn try_from(value: String) -> Result<Self, Self::Error> { Self::new(value) }
}

impl TryFrom<&str> for AgentId {
    type Error = String;
    fn try_from(value: &str) -> Result<Self, Self::Error> { Self::new(value) }
}

impl From<AgentId> for String {
    fn from(id: AgentId) -> Self { id.0 }
}

/// Machine-readable rejection disposition for `Store` (`GAP-12`) and `ToolAuthorizer` (`RT-02`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RejectionDisposition {
    Repairable,
    NeedsElicitation,
    TerminalDeny,
}

impl RejectionDisposition {
    pub const fn is_repairable(self) -> bool { matches!(self, Self::Repairable) }
    pub const fn needs_elicitation(self) -> bool { matches!(self, Self::NeedsElicitation) }
    pub const fn is_terminal(self) -> bool { matches!(self, Self::TerminalDeny) }
}

/// Integrity ordering: rank 0 is most trusted; rank 4 is least trusted (`UntrustedExternal`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrustClass {
    TrustedSystem = 0,
    VerifiedHuman = 1,
    InternalTool = 2,
    ModelGenerated = 3,
    #[default]
    UntrustedExternal = 4,
}

impl TrustClass {
    pub const fn rank(self) -> u8 { self as u8 }
    pub const fn join(self, other: Self) -> Self {
        if (self as u8) >= (other as u8) { self } else { other }
    }
    pub const fn is_tainted(self) -> bool { matches!(self, Self::UntrustedExternal) }
}

/// Epistemic class separating hard-gate evidence/policy from advisory memory (`INV-AC-02`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecordClass {
    AttestedEvidence,
    NormativePolicy,
    #[default]
    AdvisoryMemory,
}

impl RecordClass {
    pub const fn may_gate_hard_check(self) -> bool { !matches!(self, Self::AdvisoryMemory) }
}

/// Product information-flow control (IFC) label carried by records and read-set `hwm`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IfcLabel {
    pub trust_class: TrustClass,
    pub compartments: BTreeSet<String>,
    pub audience: BTreeSet<String>,
}

impl Default for IfcLabel {
    fn default() -> Self {
        Self {
            trust_class: TrustClass::UntrustedExternal,
            compartments: BTreeSet::new(),
            audience: BTreeSet::new(),
        }
    }
}

impl IfcLabel {
    pub const MAX_ROSETTA_COMPARTMENTS: usize = 8;
    pub const MAX_MOVE_COMPARTMENTS: usize = 16;
    pub const MAX_AUDIENCE_ENTRIES: usize = 16;
    pub const MAX_AUDIENCE_ENTRY_BYTES: usize = 64;

    pub fn new(trust_class: TrustClass, compartments: BTreeSet<String>, audience: BTreeSet<String>) -> Self {
        Self { trust_class, compartments, audience }
    }

    pub fn workspace_wide(trust_class: TrustClass) -> Self {
        Self {
            trust_class,
            compartments: BTreeSet::new(),
            audience: BTreeSet::from(["*".to_string()]),
        }
    }

    pub fn is_valid_compartment(compartment: &str) -> bool {
        let bytes = compartment.as_bytes();
        !bytes.is_empty()
            && bytes.len() <= 48
            && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
            && bytes.iter().all(|&b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b':' | b'-')
            })
    }

    pub fn validate(&self, max_compartments: usize, allow_empty_intersection: bool) -> Result<(), String> {
        if self.compartments.len() > max_compartments {
            return Err(format!(
                "IfcLabel has {} compartments (max {max_compartments})",
                self.compartments.len()
            ));
        }
        for comp in &self.compartments {
            if !Self::is_valid_compartment(comp) {
                return Err(format!("invalid IFC compartment '{comp}'"));
            }
        }
        if self.audience.len() > Self::MAX_AUDIENCE_ENTRIES {
            return Err(format!(
                "IfcLabel has {} audience entries (max {})",
                self.audience.len(),
                Self::MAX_AUDIENCE_ENTRIES
            ));
        }
        for entry in &self.audience {
            if entry.is_empty()
                || entry.len() > Self::MAX_AUDIENCE_ENTRY_BYTES
                || entry
                    .bytes()
                    .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
            {
                return Err(format!(
                    "invalid IFC audience entry '{entry}': expected 1..={} non-whitespace non-control bytes",
                    Self::MAX_AUDIENCE_ENTRY_BYTES
                ));
            }
        }
        if self.audience.contains("*") && self.audience.len() > 1 {
            return Err("IFC audience '*' must not be mixed with other entries".to_string());
        }
        if self.audience.is_empty() && !allow_empty_intersection {
            return Err("IFC audience cannot be empty without allow_empty_intersection".to_string());
        }
        Ok(())
    }

    pub fn join(&self, other: &Self) -> Self {
        let audience = if self.audience.len() == 1 && self.audience.contains("*") {
            other.audience.clone()
        } else if other.audience.len() == 1 && other.audience.contains("*") {
            self.audience.clone()
        } else {
            self.audience.intersection(&other.audience).cloned().collect()
        };
        Self {
            trust_class: self.trust_class.join(other.trust_class),
            compartments: self.compartments.union(&other.compartments).cloned().collect(),
            audience,
        }
    }

    pub fn try_join(
        &self,
        other: &Self,
        max_compartments: usize,
        allow_empty_intersection: bool,
    ) -> Result<Self, String> {
        self.validate(max_compartments, allow_empty_intersection)?;
        other.validate(max_compartments, allow_empty_intersection)?;
        let joined = self.join(other);
        joined.validate(max_compartments, allow_empty_intersection)?;
        Ok(joined)
    }

    pub fn flows_to(&self, target: &Self) -> bool {
        if self.trust_class > target.trust_class || !self.compartments.is_subset(&target.compartments) {
            return false;
        }
        if target.audience.is_empty() || (self.audience.len() == 1 && self.audience.contains("*")) {
            return true;
        }
        if target.audience.len() == 1 && target.audience.contains("*") {
            return false;
        }
        target.audience.is_subset(&self.audience)
    }
}

/// Returns `true` when `s` is a canonical RFC 9562 UUIDv7 string (`xxxxxxxx-xxxx-7xxx-[89ab]xxx-xxxxxxxxxxxx`).
pub fn is_uuid_v7(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (i, &ch) in bytes.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if ch != b'-' {
                return false;
            }
        } else if !ch.is_ascii_hexdigit() {
            return false;
        }
    }
    bytes[14] == b'7' && matches!(bytes[19], b'8' | b'9' | b'a' | b'b' | b'A' | b'B')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_id_validates_and_formats_topics() {
        let id = AgentId::new("worker42").unwrap();
        assert_eq!(id.as_str(), "worker42");
        assert_eq!(id.qualified("swarm").unwrap(), "swarm:worker42");
        assert_eq!(id.inbox_topic("swarm").unwrap(), "inbox:swarm:worker42");
        assert!(AgentId::new("swarm:worker42").is_err());
        assert!(AgentId::new("").is_err());
        assert!(AgentId::new(".hidden").is_err());
        assert!(serde_json::from_str::<AgentId>("\"bad:id\"").is_err());
        let roundtrip: AgentId = serde_json::from_str("\"worker-1.a\"").unwrap();
        assert_eq!(roundtrip.as_str(), "worker-1.a");
    }

    #[test]
    fn trust_record_and_disposition_fail_closed() {
        assert_eq!(TrustClass::default(), TrustClass::UntrustedExternal);
        assert!(TrustClass::UntrustedExternal.is_tainted());
        assert!(!TrustClass::ModelGenerated.is_tainted());
        assert_eq!(
            TrustClass::VerifiedHuman.join(TrustClass::ModelGenerated),
            TrustClass::ModelGenerated
        );
        assert_eq!(RecordClass::default(), RecordClass::AdvisoryMemory);
        assert!(!RecordClass::AdvisoryMemory.may_gate_hard_check());
        assert!(RecordClass::AttestedEvidence.may_gate_hard_check());
        assert!(RejectionDisposition::TerminalDeny.is_terminal());
    }

    #[test]
    fn ifc_label_join_and_validation_enforce_lattice_laws() {
        let a = IfcLabel::new(
            TrustClass::InternalTool,
            BTreeSet::from(["comp:a".to_string()]),
            BTreeSet::from(["s1".to_string(), "s2".to_string()]),
        );
        let b = IfcLabel::new(
            TrustClass::UntrustedExternal,
            BTreeSet::from(["comp:b".to_string()]),
            BTreeSet::from(["s2".to_string(), "s3".to_string()]),
        );
        let joined = a.try_join(&b, IfcLabel::MAX_MOVE_COMPARTMENTS, false).unwrap();
        assert_eq!(joined.trust_class, TrustClass::UntrustedExternal);
        assert_eq!(
            joined.compartments,
            BTreeSet::from(["comp:a".to_string(), "comp:b".to_string()])
        );
        assert_eq!(joined.audience, BTreeSet::from(["s2".to_string()]));
        assert!(a.flows_to(&joined));
        assert!(b.flows_to(&joined));
        assert!(!joined.flows_to(&a));

        let wide = IfcLabel::workspace_wide(TrustClass::TrustedSystem);
        assert_eq!(wide.join(&a), a);
        assert!(wide.flows_to(&a));
        assert!(!a.flows_to(&wide));

        let disjoint = IfcLabel::new(
            TrustClass::InternalTool,
            BTreeSet::new(),
            BTreeSet::from(["s9".to_string()]),
        );
        assert!(a.try_join(&disjoint, IfcLabel::MAX_MOVE_COMPARTMENTS, false).is_err());
        assert!(a.try_join(&disjoint, IfcLabel::MAX_MOVE_COMPARTMENTS, true).is_ok());
    }

    #[test]
    fn is_uuid_v7_validates_rfc9562_layout() {
        assert!(is_uuid_v7("0195a8f0-7c12-7abc-8def-0123456789ab"));
        assert!(is_uuid_v7("0195a8f0-7c12-7abc-b000-0123456789AB"));
        assert!(!is_uuid_v7("0195a8f0-7c12-4abc-8def-0123456789ab"));
        assert!(!is_uuid_v7("0195a8f0-7c12-7abc-cdef-0123456789ab"));
        assert!(!is_uuid_v7("not-a-uuid"));
    }
}

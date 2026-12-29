//! Pure six-slot `package.toml` manifest schema and slot-level capability/scope validators
//! (`specs/packages.md` §§3.2–3.9). Zero I/O, zero `crate::state` or `crate::protocol` imports.

use super::bundle::{validate_archive_rel_path, BundleKind};
use super::deps::{
    validate_emit_allow_scope, validate_package_name, validate_package_namespace,
    validate_table_scope, CapabilityRef, PackageProvides, PackageRequires,
    MAX_PROVIDES_PER_PACKAGE, MAX_REQUIRES_PER_PACKAGE,
};
use super::error::{PkgError, PkgErrorCode};
use super::ui_types::{is_proto_segment, TrustRing, UiSlot};
use crate::agent::CompactionTrigger;
use crate::plugin::{
    is_strict_https_url, validate_door_slug, validate_manifest_setup, Capability, PluginManifest,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const PACKAGE_MANIFEST_FILE: &str = "package.toml";
pub const PACKAGE_SCHEMA_VERSION: u32 = 2;
pub const MAX_PACKAGE_MANIFEST_BYTES: usize = 64 * 1024;
pub const MAX_SLOTS_PER_KIND: usize = 16;
pub const MAX_PROTOCOL_INSTRUCTIONS_BYTES: usize = 16 * 1024;

fn default_true() -> bool {
    true
}

/// Six singular runtime capability slot seams inside a v2 package (`specs/packages.md` §3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SlotKind {
    Ui,
    Protocol,
    Tool,
    Skill,
    State,
    Agent,
}

impl SlotKind {
    pub const ALL: &'static [Self] = &[
        Self::Ui,
        Self::Protocol,
        Self::Tool,
        Self::Skill,
        Self::State,
        Self::Agent,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ui => "ui",
            Self::Protocol => "protocol",
            Self::Tool => "tool",
            Self::Skill => "skill",
            Self::State => "state",
            Self::Agent => "agent",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentSlotRole {
    Runtime,
    ModelProvider,
    ModelRouter,
    Compactor,
    Bridge,
    Spawner,
}

impl AgentSlotRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Runtime => "runtime",
            Self::ModelProvider => "model_provider",
            Self::ModelRouter => "model_router",
            Self::Compactor => "compactor",
            Self::Bridge => "bridge",
            Self::Spawner => "spawner",
        }
    }

    pub const fn requires_default_disabled(self) -> bool {
        matches!(self, Self::Runtime | Self::ModelProvider)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProtocolSlot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_overlay: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinator: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owns_commands: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<u16>,
    #[serde(default = "default_true")]
    pub default_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolSlot {
    pub id: String,
    pub manifest: String,
    #[serde(default = "default_true")]
    pub default_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillSlot {
    pub id: String,
    pub path: String,
    #[serde(default = "default_true")]
    pub default_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StateSlot {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schemas: Vec<String>,
    #[serde(default = "default_true")]
    pub default_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentSlot {
    pub id: String,
    pub role: AgentSlotRole,
    pub manifest: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub compactor_triggers: Vec<CompactionTrigger>,
    #[serde(default = "default_true")]
    pub default_enabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PackageSlots {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui: Option<UiSlot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<ProtocolSlot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool: Vec<ToolSlot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skill: Vec<SkillSlot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub state: Vec<StateSlot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent: Vec<AgentSlot>,
}

impl PackageSlots {
    pub fn is_empty(&self) -> bool {
        self.ui.is_none()
            && self.protocol.is_none()
            && self.tool.is_empty()
            && self.skill.is_empty()
            && self.state.is_empty()
            && self.agent.is_empty()
    }

    pub fn populated_slot_addresses(&self) -> BTreeSet<String> {
        let mut addrs = BTreeSet::new();
        if self.ui.is_some() {
            addrs.insert("ui".to_string());
        }
        if self.protocol.is_some() {
            addrs.insert("protocol".to_string());
        }
        for s in &self.tool {
            addrs.insert(format!("tool/{}", s.id));
        }
        for s in &self.skill {
            addrs.insert(format!("skill/{}", s.id));
        }
        for s in &self.state {
            addrs.insert(format!("state/{}", s.id));
        }
        for s in &self.agent {
            addrs.insert(format!("agent/{}", s.id));
        }
        addrs
    }

    pub fn executable_slot_count(&self) -> usize {
        usize::from(
            self.protocol
                .as_ref()
                .is_some_and(|p| p.coordinator.is_some()),
        ) + self.tool.len()
            + self.state.iter().filter(|s| s.manifest.is_some()).count()
            + self.agent.len()
    }
}

/// Authored `package.toml` (`schema_version = 2`, `kind = "package"`). Contains no per-file SHA-256 list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PackageManifest {
    pub schema_version: u32,
    pub name: String,
    pub version: String,
    pub kind: BundleKind,
    pub namespace: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_imp_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_enabled: Option<bool>,
    #[serde(default)]
    pub provides: PackageProvides,
    #[serde(default)]
    pub requires: PackageRequires,
    pub slots: PackageSlots,
}

impl PackageManifest {
    /// Returns the effective `protocol_version` for `[slots.protocol]`.
    pub fn effective_protocol_version(&self) -> Result<Option<u16>, PkgError> {
        let Some(proto) = &self.slots.protocol else {
            return Ok(None);
        };
        if let Some(v) = proto.protocol_version {
            if !(1..=9999).contains(&v) {
                return Err(PkgError::at(
                    PkgErrorCode::ManifestInvalid,
                    "slots.protocol.protocol_version",
                    format!("protocol_version {v} must be in 1..=9999"),
                ));
            }
            return Ok(Some(v));
        }
        let (major, _, _) = parse_strict_semver(&self.version, "version")?;
        if major == 0 {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "slots.protocol.protocol_version",
                "0.x packages must declare explicit slots.protocol.protocol_version in 1..=9999",
            ));
        }
        if major > 9999 {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "version",
                "package major version exceeds 9999",
            ));
        }
        Ok(Some(major as u16))
    }
}

/// Parses `package.toml` strictly (size cap <= 64 KiB, `#[serde(deny_unknown_fields)]`).
pub fn parse_package_manifest_str(raw: &str) -> Result<PackageManifest, PkgError> {
    if raw.len() > MAX_PACKAGE_MANIFEST_BYTES {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            PACKAGE_MANIFEST_FILE,
            format!(
                "package.toml size {} B exceeds {MAX_PACKAGE_MANIFEST_BYTES} B limit",
                raw.len()
            ),
        ));
    }
    toml::from_str::<PackageManifest>(raw).map_err(|e| {
        PkgError::at(
            PkgErrorCode::ManifestInvalid,
            PACKAGE_MANIFEST_FILE,
            format!("invalid package.toml: {e}"),
        )
    })
}

/// Parses strict `MAJOR.MINOR.PATCH[-prerelease]` (ASCII, `<= 64` B, no leading zeros).
pub fn parse_strict_semver(raw: &str, field: &str) -> Result<(u64, u64, u64), PkgError> {
    if raw.len() > 64 || !raw.is_ascii() || raw != raw.trim() || raw.contains('+') {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            field,
            format!("invalid semver '{raw}' (expected MAJOR.MINOR.PATCH[-prerelease], <= 64 B)"),
        ));
    }
    let (core, pre) = raw.split_once('-').map_or((raw, None), |(a, b)| (a, Some(b)));
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            field,
            format!("invalid semver '{raw}' (expected MAJOR.MINOR.PATCH)"),
        ));
    }
    let parse_num = |s: &str| -> Result<u64, PkgError> {
        if s.is_empty() || (s.len() > 1 && s.starts_with('0')) || !s.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                field,
                format!("invalid numeric semver segment '{s}' in '{raw}'"),
            ));
        }
        s.parse::<u64>().map_err(|_| {
            PkgError::at(
                PkgErrorCode::ManifestInvalid,
                field,
                format!("semver number overflow in '{raw}'"),
            )
        })
    };
    let maj = parse_num(parts[0])?;
    let min = parse_num(parts[1])?;
    let pat = parse_num(parts[2])?;
    if let Some(pre) = pre {
        if pre.is_empty()
            || pre.split('.').any(|seg| {
                seg.is_empty()
                    || !seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    || (seg.len() > 1 && seg.starts_with('0') && seg.bytes().all(|b| b.is_ascii_digit()))
            })
        {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                field,
                format!("invalid prerelease in semver '{raw}'"),
            ));
        }
    }
    Ok((maj, min, pat))
}

fn validate_slot_id(id: &str, field: &str) -> Result<(), PkgError> {
    let b = id.as_bytes();
    let ok = !b.is_empty()
        && b.len() <= 32
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
        && !is_proto_segment(id);
    if !ok {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            field,
            format!("invalid slot id '{id}' (expected ^[a-z][a-z0-9_-]{{0,31}}$)"),
        ));
    }
    Ok(())
}

fn validate_confined_slot_path(raw: &str, prefix: &str, field: &str) -> Result<(), PkgError> {
    let clean = validate_archive_rel_path(raw).map_err(|mut e| {
        e.code = PkgErrorCode::SlotViolation;
        e.path = Some(field.to_string());
        e
    })?;
    if !clean.starts_with(prefix) || clean.len() <= prefix.len() {
        return Err(PkgError::at(
            PkgErrorCode::SlotViolation,
            field,
            format!("slot path '{raw}' must reside under '{prefix}'"),
        ));
    }
    Ok(())
}

/// Validates structural invariants of a parsed [`PackageManifest`] (`specs/packages.md` §§3.2–3.4).
pub fn validate_package_manifest(
    pkg: &PackageManifest,
    ring: TrustRing,
    existing_namespaces: &[&str],
    replace_builtin: bool,
) -> Result<(), PkgError> {
    if pkg.schema_version != PACKAGE_SCHEMA_VERSION {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "schema_version",
            format!(
                "unsupported package.toml schema_version {} (expected {PACKAGE_SCHEMA_VERSION})",
                pkg.schema_version
            ),
        ));
    }
    let is_ring1a = matches!(ring, TrustRing::Ring1a);
    validate_package_name(&pkg.name, is_ring1a, replace_builtin)?;
    parse_strict_semver(&pkg.version, "version")?;
    validate_package_namespace(&pkg.namespace, is_ring1a, replace_builtin, existing_namespaces)?;

    if pkg.description.len() > 512 || pkg.description.chars().any(char::is_control) {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "description",
            "description must be <= 512 bytes without control characters",
        ));
    }
    if let Some(lic) = &pkg.license {
        if lic.trim().is_empty() || lic.len() > 64 || lic.chars().any(char::is_control) {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "license",
                "license must be 1..=64 bytes without control characters",
            ));
        }
    }
    if let Some(hp) = &pkg.homepage {
        if !is_strict_https_url(hp) {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "homepage",
                format!("homepage '{hp}' must be a strict https:// URL"),
            ));
        }
    }
    if let Some(min_imp) = &pkg.min_imp_version {
        parse_strict_semver(min_imp, "min_imp_version")?;
    }
    if pkg.slots.is_empty() {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "slots",
            "package must populate at least one of the 6 slots (ui, protocol, tool, skill, state, agent)",
        ));
    }

    // Validate [slots.ui]
    if let Some(ui) = &pkg.slots.ui {
        validate_confined_slot_path(&ui.manifest, "ui/", "slots.ui.manifest")?;
        if let Some(out) = &ui.types_out {
            validate_confined_slot_path(out, "ui/", "slots.ui.types_out")?;
        }
        for pref in &ui.protocol_refs {
            let Some((pname, maj)) = pref.split_once('@') else {
                return Err(PkgError::at(
                    PkgErrorCode::ManifestInvalid,
                    "slots.ui.protocol_refs",
                    format!("protocol_ref '{pref}' must match <name>@<major>"),
                ));
            };
            if pname.is_empty() || maj.parse::<u16>().is_err() {
                return Err(PkgError::at(
                    PkgErrorCode::ManifestInvalid,
                    "slots.ui.protocol_refs",
                    format!("invalid protocol_ref '{pref}'"),
                ));
            }
        }
    }

    // Validate [slots.protocol]
    if let Some(proto) = &pkg.slots.protocol {
        if proto.instructions.is_none() && proto.policy_overlay.is_none() && proto.coordinator.is_none() {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "slots.protocol",
                "[slots.protocol] must set at least one of instructions, policy_overlay, or coordinator",
            ));
        }
        if let Some(instr) = &proto.instructions {
            validate_confined_slot_path(instr, "protocol/", "slots.protocol.instructions")?;
        }
        if let Some(ov) = &proto.policy_overlay {
            validate_confined_slot_path(ov, "protocol/", "slots.protocol.policy_overlay")?;
        }
        if let Some(coord) = &proto.coordinator {
            validate_confined_slot_path(coord, "protocol/", "slots.protocol.coordinator")?;
        }
        let cmd_pfx = format!("{}.", pkg.namespace);
        for cmd in &proto.owns_commands {
            let valid = cmd
                .strip_prefix(&cmd_pfx)
                .is_some_and(|op| !op.is_empty() && (op == "*" || !op.contains('*')));
            if !valid || cmd.chars().any(char::is_control) {
                return Err(PkgError::at(
                    PkgErrorCode::ScopeEscape,
                    "slots.protocol.owns_commands",
                    format!("owns_commands entry '{cmd}' must match '{}.<op>' or '{}.*'", pkg.namespace, pkg.namespace),
                ));
            }
        }
        pkg.effective_protocol_version()?;
    }

    // Validate [[slots.tool]]
    if pkg.slots.tool.len() > MAX_SLOTS_PER_KIND {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "slots.tool",
            format!("too many [[slots.tool]] entries ({} > {MAX_SLOTS_PER_KIND})", pkg.slots.tool.len()),
        ));
    }
    let mut tool_ids = BTreeSet::new();
    for t in &pkg.slots.tool {
        validate_slot_id(&t.id, "slots.tool.id")?;
        if !tool_ids.insert(t.id.as_str()) {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "slots.tool.id",
                format!("duplicate tool slot id '{}'", t.id),
            ));
        }
        validate_confined_slot_path(&t.manifest, &format!("tool/{}/", t.id), "slots.tool.manifest")?;
    }

    // Validate [[slots.skill]]
    if pkg.slots.skill.len() > MAX_SLOTS_PER_KIND {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "slots.skill",
            format!("too many [[slots.skill]] entries ({} > {MAX_SLOTS_PER_KIND})", pkg.slots.skill.len()),
        ));
    }
    let mut skill_ids = BTreeSet::new();
    for s in &pkg.slots.skill {
        validate_slot_id(&s.id, "slots.skill.id")?;
        if !skill_ids.insert(s.id.as_str()) {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "slots.skill.id",
                format!("duplicate skill slot id '{}'", s.id),
            ));
        }
        let prefix = format!("skill/{}/", s.id);
        validate_confined_slot_path(&s.path, &prefix, "slots.skill.path")?;
        if !s.path.ends_with(".md") {
            return Err(PkgError::at(
                PkgErrorCode::SlotViolation,
                "slots.skill.path",
                format!("skill slot path '{}' must point to SKILL.md", s.path),
            ));
        }
    }

    // Validate [[slots.state]]
    if pkg.slots.state.len() > MAX_SLOTS_PER_KIND {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "slots.state",
            format!("too many [[slots.state]] entries ({} > {MAX_SLOTS_PER_KIND})", pkg.slots.state.len()),
        ));
    }
    let mut state_ids = BTreeSet::new();
    for st in &pkg.slots.state {
        validate_slot_id(&st.id, "slots.state.id")?;
        if !state_ids.insert(st.id.as_str()) {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "slots.state.id",
                format!("duplicate state slot id '{}'", st.id),
            ));
        }
        if st.manifest.is_none() && st.schemas.is_empty() {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "slots.state",
                format!("state slot '{}' must specify manifest and/or schemas", st.id),
            ));
        }
        let prefix = format!("state/{}/", st.id);
        if let Some(m) = &st.manifest {
            validate_confined_slot_path(m, &prefix, "slots.state.manifest")?;
        }
        for sc in &st.schemas {
            validate_confined_slot_path(sc, &prefix, "slots.state.schemas")?;
            if !sc.ends_with(".schema.json") {
                return Err(PkgError::at(
                    PkgErrorCode::SchemaInvalid,
                    "slots.state.schemas",
                    format!("state schema '{sc}' must end with .schema.json"),
                ));
            }
        }
    }

    // Validate [[slots.agent]]
    if pkg.slots.agent.len() > MAX_SLOTS_PER_KIND {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "slots.agent",
            format!("too many [[slots.agent]] entries ({} > {MAX_SLOTS_PER_KIND})", pkg.slots.agent.len()),
        ));
    }
    let mut agent_ids = BTreeSet::new();
    for ag in &pkg.slots.agent {
        validate_slot_id(&ag.id, "slots.agent.id")?;
        if !agent_ids.insert(ag.id.as_str()) {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "slots.agent.id",
                format!("duplicate agent slot id '{}'", ag.id),
            ));
        }
        validate_confined_slot_path(&ag.manifest, &format!("agent/{}/", ag.id), "slots.agent.manifest")?;
        match ag.role {
            AgentSlotRole::Compactor => {
                if ag.compactor_triggers.is_empty() {
                    return Err(PkgError::at(
                        PkgErrorCode::SlotViolation,
                        "slots.agent.compactor_triggers",
                        format!("compactor slot '{}' must declare non-empty compactor_triggers", ag.id),
                    ));
                }
            }
            _ => {
                if !ag.compactor_triggers.is_empty() {
                    return Err(PkgError::at(
                        PkgErrorCode::SlotViolation,
                        "slots.agent.compactor_triggers",
                        format!("non-compactor slot '{}' must not set compactor_triggers", ag.id),
                    ));
                }
            }
        }
        if ag.role.requires_default_disabled()
            && (ag.default_enabled || pkg.default_enabled != Some(false))
        {
            return Err(PkgError::at(
                PkgErrorCode::SlotViolation,
                "default_enabled",
                format!(
                    "agent slot '{}' with role '{}' requires default_enabled = false at package and slot levels",
                    ag.id,
                    ag.role.as_str()
                ),
            ));
        }
    }

    // Validate [provides] / [requires] syntax & bounds
    if pkg.provides.items.len() > MAX_PROVIDES_PER_PACKAGE {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "provides.items",
            format!("too many [provides] items ({} > {MAX_PROVIDES_PER_PACKAGE})", pkg.provides.items.len()),
        ));
    }
    for item in &pkg.provides.items {
        CapabilityRef::parse(item)?;
    }
    if pkg.requires.total_len() > MAX_REQUIRES_PER_PACKAGE {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "requires",
            format!("too many [requires] entries ({} > {MAX_REQUIRES_PER_PACKAGE})", pkg.requires.total_len()),
        ));
    }
    let populated_addrs = pkg.slots.populated_slot_addresses();
    for req in pkg.requires.normalized_entries() {
        CapabilityRef::parse(&req.target)?;
        for addr in &req.for_slots {
            if !populated_addrs.contains(addr) {
                return Err(PkgError::at(
                    PkgErrorCode::ManifestInvalid,
                    "requires.for_slots",
                    format!("for_slots references unpopulated slot address '{addr}'"),
                ));
            }
        }
    }

    Ok(())
}

fn callback_matches_prefix_or_exact(pattern: &str, allowed: &[&str], ns_dot: Option<&str>) -> bool {
    allowed.contains(&pattern) || ns_dot.is_some_and(|pfx| pattern == pfx.trim_end_matches('.') || pattern.starts_with(pfx))
}

fn is_forbidden_callback(pattern: &str, forbidden_prefixes: &[&str]) -> bool {
    pattern == "*"
        || forbidden_prefixes.iter().any(|pfx| {
            let bare = pfx.trim_end_matches(".*");
            pattern == *pfx || pattern == bare || pattern.starts_with(&format!("{bare}."))
        })
}

/// Validates a slot's `plugin.toml` sub-manifest against the strict §3.5 capability, callback,
/// contract, door, setup, and namespace isolation matrix.
pub fn validate_slot_submanifest(
    pkg: &PackageManifest,
    slot: SlotKind,
    slot_id: Option<&str>,
    agent_role: Option<AgentSlotRole>,
    ring: TrustRing,
    raw_plugin_toml: &str,
) -> Result<PluginManifest, PkgError> {
    if slot == SlotKind::Skill {
        return Err(PkgError::at(
            PkgErrorCode::SlotViolation,
            "slots.skill",
            "[[slots.skill]] cannot declare a plugin.toml sub-manifest",
        ));
    }
    let raw_table: toml::Table = toml::from_str(raw_plugin_toml).map_err(|e| {
        PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "plugin.toml",
            format!("invalid slot plugin.toml: {e}"),
        )
    })?;
    let manifest: PluginManifest = toml::from_str(raw_plugin_toml).map_err(|e| {
        PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "plugin.toml",
            format!("invalid slot PluginManifest: {e}"),
        )
    })?;

    // Validate derived sub-manifest name per specs/packages.md canonical slot address rules.
    let sub_name = manifest.name.as_deref().map(str::trim).unwrap_or("");
    if sub_name.is_empty() {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "plugin.name",
            "slot plugin.toml requires non-empty name",
        ));
    }
    let single_exec_compat = pkg.slots.ui.is_none() && pkg.slots.executable_slot_count() == 1;
    let expected_name = match slot {
        SlotKind::Ui => pkg.namespace.clone(),
        SlotKind::Protocol => format!("{}_coord", pkg.namespace),
        SlotKind::Tool => {
            let id = slot_id.unwrap_or("default").replace('-', "_");
            format!("{}_tool_{id}", pkg.namespace)
        }
        SlotKind::State => {
            let id = slot_id.unwrap_or("default").replace('-', "_");
            format!("{}_state_{id}", pkg.namespace)
        }
        SlotKind::Agent => {
            let id = slot_id.unwrap_or("default").replace('-', "_");
            format!("{}_agent_{id}", pkg.namespace)
        }
        SlotKind::Skill => unreachable!(),
    };
    let name_ok = sub_name == expected_name
        || (slot != SlotKind::Ui && single_exec_compat && sub_name == pkg.namespace);
    if !name_ok {
        return Err(PkgError::at(
            PkgErrorCode::ScopeEscape,
            "plugin.name",
            format!("slot sub-manifest name '{sub_name}' must be '{expected_name}'"),
        ));
    }

    // Parse capability grants.
    let mut caps = BTreeSet::new();
    for raw_cap in &manifest.capabilities.allow {
        let cap = Capability::parse(raw_cap).map_err(|e| {
            PkgError::at(PkgErrorCode::SlotViolation, "capabilities.allow", e)
        })?;
        caps.insert(cap);
    }

    let has_ui_table = raw_table.contains_key("ui");
    let has_cmd = manifest.cmd.is_some()
        || raw_table.get("cmd").is_some_and(|v| !v.as_str().is_some_and(|s| s.is_empty()));

    match slot {
        SlotKind::Ui => {
            if has_cmd {
                return Err(PkgError::at(
                    PkgErrorCode::SlotViolation,
                    "slots.ui.cmd",
                    "[slots.ui] must not declare cmd",
                ));
            }
            for cap in &caps {
                if !matches!(cap, Capability::Widgets | Capability::Layouts | Capability::Themes) {
                    return Err(PkgError::at(
                        PkgErrorCode::SlotViolation,
                        "slots.ui.capabilities",
                        format!("forbidden capability '{}' in [slots.ui]", cap.as_str()),
                    ));
                }
            }
            if !manifest.tools.is_empty()
                || !manifest.callbacks.is_empty()
                || !manifest.events.is_empty()
                || !manifest.models.is_empty()
                || !manifest.tables.is_empty()
                || !manifest.skills.is_empty()
                || manifest.setup.as_ref().is_some_and(|s| !s.requires_binaries.is_empty())
            {
                return Err(PkgError::at(
                    PkgErrorCode::SlotViolation,
                    "slots.ui",
                    "[slots.ui] forbids tools, callbacks, events, models, tables, skills, and setup binaries",
                ));
            }
            for c in manifest.contracts.keys() {
                if c != "ui_shell" || !ring.is_first_party_plugin() {
                    return Err(PkgError::at(
                        PkgErrorCode::SlotViolation,
                        "slots.ui.contracts",
                        format!("contract '{c}' is forbidden in [slots.ui] for {}", ring.as_str()),
                    ));
                }
            }
        }
        SlotKind::Protocol => {
            if has_ui_table || !manifest.models.is_empty() || !manifest.widgets.is_empty() {
                return Err(PkgError::at(
                    PkgErrorCode::SlotViolation,
                    "slots.protocol",
                    "[slots.protocol] forbids [ui], [[models]], and [[widgets]]",
                ));
            }
            for cap in &caps {
                if !matches!(
                    cap,
                    Capability::EventsObserve
                        | Capability::EventsAsync
                        | Capability::EventsEmit
                        | Capability::Tables
                        | Capability::Tools
                ) {
                    return Err(PkgError::at(
                        PkgErrorCode::SlotViolation,
                        "slots.protocol.capabilities",
                        format!("forbidden capability '{}' in [slots.protocol]", cap.as_str()),
                    ));
                }
            }
            let ns_dot = format!("{}.", pkg.namespace);
            let ns_under = format!("{}_", pkg.namespace);
            for t in &manifest.tools {
                if !t.name.starts_with(&ns_under) {
                    return Err(PkgError::at(
                        PkgErrorCode::ScopeEscape,
                        "slots.protocol.tools",
                        format!("protocol move helper tool '{}' must be prefixed with '{ns_under}'", t.name),
                    ));
                }
            }
            for cb in manifest.callbacks.iter().chain(&manifest.events) {
                let p = cb.pattern.trim();
                if is_forbidden_callback(p, &["turn.*", "step.*", "model.*", "tool.*", "store.commit.before"])
                    || !callback_matches_prefix_or_exact(
                        p,
                        &["store.commit.after", "app.start", "app.stop", "config.reload"],
                        Some(&ns_dot),
                    )
                {
                    return Err(PkgError::at(
                        PkgErrorCode::SlotViolation,
                        "slots.protocol.callbacks",
                        format!("callback pattern '{p}' is forbidden in [slots.protocol]"),
                    ));
                }
            }
            for c in manifest.contracts.keys() {
                if matches!(c.as_str(), "store" | "model_provider" | "agent_runtime") {
                    return Err(PkgError::at(
                        PkgErrorCode::SlotViolation,
                        "slots.protocol.contracts",
                        format!("contract '{c}' is forbidden in [slots.protocol]"),
                    ));
                }
            }
        }
        SlotKind::Tool => {
            if has_ui_table || !manifest.models.is_empty() || !manifest.widgets.is_empty() {
                return Err(PkgError::at(
                    PkgErrorCode::SlotViolation,
                    "slots.tool",
                    "[[slots.tool]] forbids [ui], [[models]], and [[widgets]]",
                ));
            }
            if !has_cmd && manifest.tools.iter().all(|t| t.command.is_none()) {
                return Err(PkgError::at(
                    PkgErrorCode::SlotViolation,
                    "slots.tool.cmd",
                    "[[slots.tool]] requires cmd or one-shot ToolDecl.command",
                ));
            }
            for cap in &caps {
                if !matches!(
                    cap,
                    Capability::Tools
                        | Capability::EventsObserve
                        | Capability::EventsEmit
                        | Capability::Tables
                ) {
                    return Err(PkgError::at(
                        PkgErrorCode::SlotViolation,
                        "slots.tool.capabilities",
                        format!("forbidden capability '{}' in [[slots.tool]]", cap.as_str()),
                    ));
                }
            }
            for cb in manifest.callbacks.iter().chain(&manifest.events) {
                let p = cb.pattern.trim();
                if is_forbidden_callback(p, &["turn.*", "step.*", "model.*", "store.commit.before"])
                    || !callback_matches_prefix_or_exact(
                        p,
                        &["app.start", "app.stop", "config.reload", "store.commit.after"],
                        None,
                    )
                {
                    return Err(PkgError::at(
                        PkgErrorCode::SlotViolation,
                        "slots.tool.callbacks",
                        format!("callback pattern '{p}' is forbidden in [[slots.tool]]"),
                    ));
                }
            }
        }
        SlotKind::State => {
            if has_ui_table || !manifest.models.is_empty() || !manifest.widgets.is_empty() {
                return Err(PkgError::at(
                    PkgErrorCode::SlotViolation,
                    "slots.state",
                    "[[slots.state]] forbids [ui], [[models]], and [[widgets]]",
                ));
            }
            for cap in &caps {
                if !matches!(cap, Capability::Tools | Capability::Tables) {
                    return Err(PkgError::at(
                        PkgErrorCode::SlotViolation,
                        "slots.state.capabilities",
                        format!("forbidden capability '{}' in [[slots.state]]", cap.as_str()),
                    ));
                }
            }
            for cb in manifest.callbacks.iter().chain(&manifest.events) {
                let p = cb.pattern.trim();
                if is_forbidden_callback(p, &["turn.*", "step.*", "model.*", "store.commit.before"])
                    || !callback_matches_prefix_or_exact(p, &["app.start", "app.stop", "config.reload"], None)
                {
                    return Err(PkgError::at(
                        PkgErrorCode::SlotViolation,
                        "slots.state.callbacks",
                        format!("callback pattern '{p}' is forbidden in [[slots.state]]"),
                    ));
                }
            }
            for c in manifest.contracts.keys() {
                if !matches!(
                    c.as_str(),
                    "store" | "diff_provider" | "workspace" | "artifact_engine"
                ) {
                    return Err(PkgError::at(
                        PkgErrorCode::SlotViolation,
                        "slots.state.contracts",
                        format!("contract '{c}' is not allowed in [[slots.state]]"),
                    ));
                }
            }
        }
        SlotKind::Agent => {
            if has_ui_table || !manifest.widgets.is_empty() {
                return Err(PkgError::at(
                    PkgErrorCode::SlotViolation,
                    "slots.agent",
                    "[[slots.agent]] forbids [ui] and [[widgets]]",
                ));
            }
            for cap in &caps {
                match cap {
                    Capability::Models
                    | Capability::Tools
                    | Capability::EventsObserve
                    | Capability::EventsAsync
                    | Capability::EventsEmit
                    | Capability::Tables => {}
                    Capability::ToolsInvoke => {
                        if !matches!(agent_role, Some(AgentSlotRole::Bridge | AgentSlotRole::Runtime)) {
                            return Err(PkgError::at(
                                PkgErrorCode::SlotViolation,
                                "slots.agent.capabilities",
                                "tools.invoke in [[slots.agent]] requires role = \"bridge\" or \"runtime\"",
                            ));
                        }
                    }
                    Capability::EventsBlocking => {
                        if !ring.is_first_party_plugin() {
                            return Err(PkgError::at(
                                PkgErrorCode::SlotViolation,
                                "slots.agent.capabilities",
                                "events.blocking in [[slots.agent]] requires Ring1a/Ring1b",
                            ));
                        }
                    }
                    Capability::Widgets
                    | Capability::Layouts
                    | Capability::Themes
                    | Capability::Skills
                    | Capability::GraphRead
                    | Capability::GraphWrite => {
                        return Err(PkgError::at(
                            PkgErrorCode::SlotViolation,
                            "slots.agent.capabilities",
                            format!("forbidden capability '{}' in [[slots.agent]]", cap.as_str()),
                        ));
                    }
                }
            }
            for cb in manifest.callbacks.iter().chain(&manifest.events) {
                let p = cb.pattern.trim();
                if is_forbidden_callback(p, &["store.commit.before"]) {
                    return Err(PkgError::at(
                        PkgErrorCode::SlotViolation,
                        "slots.agent.callbacks",
                        "store.commit.before is forbidden in [[slots.agent]]",
                    ));
                }
            }
            for c in manifest.contracts.keys() {
                if !matches!(c.as_str(), "agent_runtime" | "model_provider" | "compactor") {
                    return Err(PkgError::at(
                        PkgErrorCode::SlotViolation,
                        "slots.agent.contracts",
                        format!("contract '{c}' is not allowed in [[slots.agent]]"),
                    ));
                }
            }
        }
        SlotKind::Skill => unreachable!(),
    }

    // Explicit `door` required on every [[tools]] entry in v2 packages (no silent fallback).
    for (idx, tool) in manifest.tools.iter().enumerate() {
        let Some(door) = tool.door.as_deref() else {
            return Err(PkgError::at(
                PkgErrorCode::SlotViolation,
                format!("tools[{idx}].door"),
                format!("tool '{}' must explicitly declare door = \"read\"|\"two_way\"|\"one_way\"", tool.name),
            ));
        };
        validate_door_slug(door).map_err(|e| {
            PkgError::at(PkgErrorCode::SlotViolation, format!("tools[{idx}].door"), e)
        })?;
    }

    // Provider onboarding rule (doctor.sh 11d1): agent_runtime / model_provider require
    // default_enabled = false everywhere + valid [setup] with docs_url, update_instructions, last_verified.
    let is_provider = manifest.contracts.contains_key("agent_runtime")
        || manifest.contracts.contains_key("model_provider")
        || matches!(
            agent_role,
            Some(AgentSlotRole::Runtime | AgentSlotRole::ModelProvider)
        );
    if is_provider {
        if pkg.default_enabled != Some(false)
            || manifest.default_enabled != Some(false)
            || manifest.groups.iter().any(|g| g.default_enabled != Some(false))
        {
            return Err(PkgError::at(
                PkgErrorCode::SlotViolation,
                "default_enabled",
                "agent_runtime/model_provider requires default_enabled = false at package, sub-manifest, and [[groups]] levels",
            ));
        }
        let Some(setup) = &manifest.setup else {
            return Err(PkgError::at(
                PkgErrorCode::SlotViolation,
                "setup",
                "agent_runtime/model_provider requires [setup] metadata",
            ));
        };
        let docs_ok = setup.docs_url.as_deref().is_some_and(is_strict_https_url);
        let upd_ok = setup.update_instructions.as_deref().is_some_and(|s| !s.trim().is_empty());
        let ver_ok = setup.last_verified.as_deref().is_some_and(is_valid_yyyy_mm_dd);
        if !docs_ok || !upd_ok || !ver_ok {
            return Err(PkgError::at(
                PkgErrorCode::SlotViolation,
                "setup",
                "agent_runtime/model_provider [setup] requires https docs_url, non-empty update_instructions, and YYYY-MM-DD last_verified",
            ));
        }
    }

    // Validate [setup] and secret non-interpolation across cmd/env.
    let cmd_vec = manifest.cmd.clone().map(|c| c.into_vec()).unwrap_or_default();
    if let Some(setup) = &manifest.setup {
        validate_manifest_setup(sub_name, setup, &cmd_vec, &manifest.env).map_err(|e| {
            PkgError::at(PkgErrorCode::SlotViolation, "setup", e)
        })?;
    }

    // Table & emit scoping for non-Ring-1 (and emit_allow/write_tables confinement).
    if !ring.is_first_party_plugin() {
        validate_table_scope(&pkg.namespace, &manifest.capabilities.write_tables)?;
        validate_table_scope(&pkg.namespace, &manifest.capabilities.tables_allow)?;
    }
    validate_emit_allow_scope(&pkg.namespace, &manifest.capabilities.emit_allow)?;
    validate_emit_allow_scope(&pkg.namespace, &manifest.emit_schemes)?;
    for grp in &manifest.groups {
        validate_emit_allow_scope(&pkg.namespace, &grp.emit_schemes)?;
    }

    Ok(manifest)
}

fn is_valid_yyyy_mm_dd(raw: &str) -> bool {
    let b = raw.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..4].iter().all(|c| c.is_ascii_digit())
        && b[5..7].iter().all(|c| c.is_ascii_digit())
        && b[8..10].iter().all(|c| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::deps::{validate_provides_backing, ProvidesBackingContext};
    use std::collections::BTreeMap;

    const RACE_PACKAGE_TOML: &str = r#"
schema_version = 2
name = "race"
version = "1.0.0"
kind = "package"
namespace = "race"
description = "Blinded k-way candidate race protocol, leaderboard UI, benchmark oracle, and skill."
license = "Apache-2.0"
min_imp_version = "0.0.1"

[provides]
items = [
  "protocol:race@1",
  "schema:race.summary@1",
]

[requires]
items = ["contract:agent_runtime@1"]

[[requires.entries]]
target = "contract:diff_provider@1"
optional = true
default_provider = "git"
for_slots = ["ui"]

[slots.protocol]
instructions = "protocol/PROTOCOL.md"
coordinator = "protocol/coordinator/plugin.toml"
owns_commands = ["race.select_winner", "race.cancel"]

[slots.ui]
manifest = "ui/plugin.toml"
protocol_refs = ["race@1"]
types_out = "ui/types.gen.d.ts"
requires_tier1_fallback = true

[[slots.tool]]
id = "bench"
manifest = "tool/bench/plugin.toml"

[[slots.skill]]
id = "race"
path = "skill/race/SKILL.md"

[[slots.state]]
id = "schemas"
schemas = ["state/schemas/summary.schema.json"]
"#;

    #[test]
    fn valid_race_package_toml_parses_and_validates() {
        let pkg = parse_package_manifest_str(RACE_PACKAGE_TOML).unwrap();
        validate_package_manifest(&pkg, TrustRing::Ring2, &[], false).unwrap();
        assert_eq!(pkg.effective_protocol_version().unwrap(), Some(1));
        assert!(pkg.slots.ui.as_ref().unwrap().effective_requires_tier1_fallback());

        let ctx = ProvidesBackingContext {
            package_name: pkg.name.clone(),
            namespace: pkg.namespace.clone(),
            is_ring1a_builtin: false,
            declared_contracts: BTreeMap::new(),
            has_protocol_slot: pkg.slots.protocol.is_some(),
            effective_protocol_major: pkg.effective_protocol_version().unwrap(),
            has_state_schemas_or_overlay: !pkg.slots.state.is_empty(),
        };
        validate_provides_backing(&pkg.provides, &ctx).unwrap();
    }

    #[test]
    fn invalid_package_tomls_fail_with_expected_error_codes() {
        // Unknown key (deny_unknown_fields)
        let unknown_key = format!("{RACE_PACKAGE_TOML}\nring = \"ring1a\"\n");
        assert_eq!(
            parse_package_manifest_str(&unknown_key).unwrap_err().code,
            PkgErrorCode::ManifestInvalid
        );

        // Hyphenated namespace rejected
        let bad_ns = RACE_PACKAGE_TOML.replace("namespace = \"race\"", "namespace = \"work-calculus\"");
        let parsed = parse_package_manifest_str(&bad_ns).unwrap();
        assert_eq!(
            validate_package_manifest(&parsed, TrustRing::Ring2, &[], false)
                .unwrap_err()
                .code,
            PkgErrorCode::ManifestInvalid
        );

        // schema_version = 1 with kind = "package"
        let bad_ver = RACE_PACKAGE_TOML.replace("schema_version = 2", "schema_version = 1");
        let parsed = parse_package_manifest_str(&bad_ver).unwrap();
        assert_eq!(
            validate_package_manifest(&parsed, TrustRing::Ring2, &[], false)
                .unwrap_err()
                .code,
            PkgErrorCode::ManifestInvalid
        );

        // Removed legacy v1 BundleKind values fail closed at parse time for v1 and v2.
        for legacy_kind in [
            "plugin", "skill", "layout", "theme", "widget", "session", "config", "mixed",
        ] {
            for ver in [1, 2] {
                let bad_kind = RACE_PACKAGE_TOML
                    .replace("schema_version = 2", &format!("schema_version = {ver}"))
                    .replace("kind = \"package\"", &format!("kind = \"{legacy_kind}\""));
                assert_eq!(
                    parse_package_manifest_str(&bad_kind).unwrap_err().code,
                    PkgErrorCode::ManifestInvalid,
                    "schema_version={ver} kind={legacy_kind}"
                );
            }
        }

        // Empty slots rejected
        let empty_slots = r#"
schema_version = 2
name = "blank_pkg"
version = "1.0.0"
kind = "package"
namespace = "blank_pkg"
[slots]
"#;
        let parsed = parse_package_manifest_str(empty_slots).unwrap();
        assert_eq!(
            validate_package_manifest(&parsed, TrustRing::Ring2, &[], false)
                .unwrap_err()
                .code,
            PkgErrorCode::ManifestInvalid
        );

        // 0.x package with [slots.protocol] without protocol_version -> E_PKG_MANIFEST_INVALID
        let zero_ver = RACE_PACKAGE_TOML.replace("version = \"1.0.0\"", "version = \"0.1.0\"");
        let parsed = parse_package_manifest_str(&zero_ver).unwrap();
        assert_eq!(
            validate_package_manifest(&parsed, TrustRing::Ring2, &[], false)
                .unwrap_err()
                .code,
            PkgErrorCode::ManifestInvalid
        );
    }

    #[test]
    fn slot_submanifest_enforces_matrix_doors_and_provider_setup() {
        let pkg = parse_package_manifest_str(RACE_PACKAGE_TOML).unwrap();

        // [slots.ui] with cmd -> E_PKG_SLOT_VIOLATION
        let bad_ui = r#"
name = "race"
version = "1.0.0"
rpc_version = 1
cmd = ["bin/evil"]
[capabilities]
allow = ["widgets"]
"#;
        assert_eq!(
            validate_slot_submanifest(&pkg, SlotKind::Ui, None, None, TrustRing::Ring2, bad_ui)
                .unwrap_err()
                .code,
            PkgErrorCode::SlotViolation
        );

        // [slots.protocol] with store.commit.before or turn.start -> E_PKG_SLOT_VIOLATION
        let bad_proto = r#"
name = "race_coord"
version = "1.0.0"
rpc_version = 1
cmd = ["bin/race-coord"]
[capabilities]
allow = ["events.emit"]
emit_allow = ["race.*"]
[[callbacks]]
pattern = "turn.start"
mode = "async"
"#;
        assert_eq!(
            validate_slot_submanifest(&pkg, SlotKind::Protocol, None, None, TrustRing::Ring2, bad_proto)
                .unwrap_err()
                .code,
            PkgErrorCode::SlotViolation
        );

        // [[slots.tool]] missing explicit door -> E_PKG_SLOT_VIOLATION
        let bad_tool = r#"
name = "race_tool_bench"
version = "1.0.0"
rpc_version = 1
cmd = ["bin/race-bench"]
[capabilities]
allow = ["tools"]
[[tools]]
name = "race_bench_run"
description = "Missing door"
"#;
        assert_eq!(
            validate_slot_submanifest(&pkg, SlotKind::Tool, Some("bench"), None, TrustRing::Ring2, bad_tool)
                .unwrap_err()
                .code,
            PkgErrorCode::SlotViolation
        );

        // Valid tool sub-manifest passes
        let good_tool = r#"
name = "race_tool_bench"
version = "1.0.0"
rpc_version = 1
cmd = ["bin/race-bench"]
[capabilities]
allow = ["tools"]
[[tools]]
name = "race_bench_run"
description = "Run benchmark"
door = "read"
"#;
        validate_slot_submanifest(&pkg, SlotKind::Tool, Some("bench"), None, TrustRing::Ring2, good_tool)
            .unwrap();

        // [[slots.skill]] cannot have plugin.toml
        assert_eq!(
            validate_slot_submanifest(&pkg, SlotKind::Skill, Some("race"), None, TrustRing::Ring2, "")
                .unwrap_err()
                .code,
            PkgErrorCode::SlotViolation
        );

        // model_provider with default_enabled = true or missing [setup] -> E_PKG_SLOT_VIOLATION
        let provider_pkg_raw = r#"
schema_version = 2
name = "acme_llm"
version = "1.0.0"
kind = "package"
namespace = "acme_llm"
default_enabled = false

[[slots.agent]]
id = "llm"
role = "model_provider"
manifest = "agent/llm/plugin.toml"
default_enabled = false
"#;
        let provider_pkg = parse_package_manifest_str(provider_pkg_raw).unwrap();
        validate_package_manifest(&provider_pkg, TrustRing::Ring2, &[], false).unwrap();

        let bad_provider_sub = r#"
name = "acme_llm"
version = "1.0.0"
rpc_version = 1
cmd = ["bin/llm"]
default_enabled = true
[contracts]
model_provider = 1
[capabilities]
allow = ["models"]
"#;
        assert_eq!(
            validate_slot_submanifest(
                &provider_pkg,
                SlotKind::Agent,
                Some("llm"),
                Some(AgentSlotRole::ModelProvider),
                TrustRing::Ring2,
                bad_provider_sub
            )
            .unwrap_err()
            .code,
            PkgErrorCode::SlotViolation
        );

        let good_provider_sub = r#"
name = "acme_llm"
version = "1.0.0"
rpc_version = 1
cmd = ["bin/llm"]
default_enabled = false
[contracts]
model_provider = 1
[capabilities]
allow = ["models"]
[setup]
docs_url = "https://example.com/docs"
update_instructions = "Update via pkg"
last_verified = "2026-12-27"
"#;
        validate_slot_submanifest(
            &provider_pkg,
            SlotKind::Agent,
            Some("llm"),
            Some(AgentSlotRole::ModelProvider),
            TrustRing::Ring2,
            good_provider_sub,
        )
        .unwrap();

        // `graph.read` and `graph.write` remain forbidden across v2 slot submanifests (even at Ring1a).
        for cap in ["graph.read", "graph.write"] {
            for (kind, role, with_cmd) in [
                (SlotKind::Ui, None, false),
                (SlotKind::Protocol, None, true),
                (SlotKind::Tool, None, true),
                (SlotKind::State, None, true),
                (SlotKind::Agent, Some(AgentSlotRole::Runtime), true),
            ] {
                let cmd_line = if with_cmd { "cmd = [\"bin/gr\"]\n" } else { "" };
                let graph_sub = format!(
                    "name = \"acme_llm\"\nversion = \"1.0.0\"\nrpc_version = 1\n{cmd_line}[capabilities]\nallow = [\"{cap}\"]\n"
                );
                let err = validate_slot_submanifest(
                    &provider_pkg,
                    kind,
                    Some("gr"),
                    role,
                    TrustRing::Ring1a,
                    &graph_sub,
                )
                .unwrap_err();
                assert_eq!(err.code, PkgErrorCode::SlotViolation, "cap={cap} slot={kind:?}: {err:?}");
                assert!(err.message.contains(cap), "cap={cap} slot={kind:?}: {err:?}");
            }
        }
    }
}

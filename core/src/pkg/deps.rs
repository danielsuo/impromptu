//! Declarative `[provides]` / `[requires]`, namespace collision, ownership, and dependency
//! cycle validation (`specs/packages.md` §§3.2, 3.4, 3.5, 3.9).

use super::error::{PkgError, PkgErrorCode};
use super::ui_types::is_proto_segment;
use crate::plugin::is_reserved_core_table;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_REQUIRES_PER_PACKAGE: usize = 32;
pub const MAX_PROVIDES_PER_PACKAGE: usize = 32;

/// Reserved package names forbidden to third-party packages (`specs/packages.md` §3.2).
pub const RESERVED_PACKAGE_NAMES: &[&str] = &[
    "local",
    "core",
    "impromptu",
    "state",
    "protocol",
    "protocols",
    "tool",
    "tools",
    "ui",
    "skill",
    "pkg",
    "packages",
    "policy",
    "ac",
    "system",
    "host",
    "default",
    "solo",
    "core-tools",
    "empty",
    "providers",
    "inbox",
    "channel",
];

/// Additional slugs forbidden specifically as `namespace` (`specs/packages.md` §3.2).
pub const RESERVED_NAMESPACE_ONLY: &[&str] = &[
    "cmd", "lease", "node", "edge", "blob", "human", "role", "status",
];

/// First-party names/namespaces restricted strictly to compiled-in `TrustRing::Ring1a`.
pub const RING1A_ONLY_PACKAGE_NAMES: &[&str] =
    &["imp", "store", "agent", "skills", "work-calculus"];
pub const RING1A_ONLY_NAMESPACES: &[&str] =
    &["imp", "store", "agent", "skills", "wc", "work_calculus"];

/// Canonical capability reference kind (`contract | protocol | schema`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityRefKind {
    Contract,
    Protocol,
    Schema,
}

impl CapabilityRefKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Contract => "contract",
            Self::Protocol => "protocol",
            Self::Schema => "schema",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, PkgError> {
        match raw {
            "contract" => Ok(Self::Contract),
            "protocol" => Ok(Self::Protocol),
            "schema" => Ok(Self::Schema),
            other => Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "capability_ref",
                format!(
                    "invalid capability ref kind '{other}' (expected contract, protocol, or schema; package pinning is forbidden)"
                ),
            )),
        }
    }
}

/// Parsed canonical capability reference: `<kind>:<ident>@<major>`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
pub struct CapabilityRef {
    pub kind: CapabilityRefKind,
    pub ident: String,
    pub major: u16,
}

impl CapabilityRef {
    pub fn parse(raw: &str) -> Result<Self, PkgError> {
        let Some((kind_str, rest)) = raw.split_once(':') else {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "capability_ref",
                format!("capability ref '{raw}' must match <kind>:<ident>@<major>"),
            ));
        };
        let kind = CapabilityRefKind::parse(kind_str)?;
        let Some((ident, major_str)) = rest.split_once('@') else {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "capability_ref",
                format!("capability ref '{raw}' missing @<major> version"),
            ));
        };
        if !is_valid_cap_ident(ident) {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "capability_ref",
                format!("invalid capability identifier '{ident}' in '{raw}'"),
            ));
        }
        if major_str.is_empty()
            || major_str.starts_with('0')
            || !major_str.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "capability_ref",
                format!("invalid major version '{major_str}' in '{raw}' (expected 1..=9999 without leading zeros)"),
            ));
        }
        let major: u16 = major_str.parse().map_err(|_| {
            PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "capability_ref",
                format!("invalid major version '{major_str}' in '{raw}'"),
            )
        })?;
        if !(1..=9999).contains(&major) {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "capability_ref",
                format!("major version {major} in '{raw}' must be in 1..=9999"),
            ));
        }
        Ok(Self { kind, ident: ident.to_string(), major })
    }

    pub fn canonical(&self) -> String {
        format!("{}:{}@{}", self.kind.as_str(), self.ident, self.major)
    }
}

fn is_valid_cap_ident(ident: &str) -> bool {
    let b = ident.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_lowercase()
        && !ident.contains("..")
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'.' | b'-'))
        && ident.split(['.', '-']).all(|seg| !seg.is_empty() && !is_proto_segment(seg))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PackageProvides {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RequirementSpec {
    pub target: String,
    #[serde(default)]
    pub optional: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub for_slots: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PackageRequires {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<RequirementSpec>,
}

impl PackageRequires {
    pub fn normalized_entries(&self) -> Vec<RequirementSpec> {
        let mut out = Vec::with_capacity(self.items.len() + self.entries.len());
        for target in &self.items {
            out.push(RequirementSpec {
                target: target.clone(),
                optional: false,
                default_provider: None,
                for_slots: Vec::new(),
            });
        }
        out.extend(self.entries.iter().cloned());
        out
    }

    pub fn total_len(&self) -> usize {
        self.items.len() + self.entries.len()
    }
}

/// Validates `_`-prefix-free namespace separation (`foo` vs `foo_bar`, `specs/packages.md` §3.2).
pub fn validate_namespace_underscore_prefix_free(
    candidate: &str,
    existing_or_reserved: &[&str],
    allow_self_upgrade: bool,
) -> Result<(), PkgError> {
    for &other in existing_or_reserved {
        if candidate == other {
            if allow_self_upgrade {
                continue;
            }
            return Err(PkgError::at(
                PkgErrorCode::ReservedName,
                "namespace",
                format!("namespace '{candidate}' collides with existing/reserved namespace '{other}'"),
            ));
        }
        if candidate.starts_with(&format!("{other}_")) || other.starts_with(&format!("{candidate}_")) {
            return Err(PkgError::at(
                PkgErrorCode::ReservedName,
                "namespace",
                format!(
                    "namespace '{candidate}' violates _-prefix-free rule against '{other}' (prevents <ns>_* scope overlap)"
                ),
            ));
        }
    }
    Ok(())
}

/// Validates a package `name` (`^[a-z][a-z0-9_-]{0,63}$`) against reserved/Ring1a-only names.
pub fn validate_package_name(
    name: &str,
    is_ring1a_builtin: bool,
    replace_builtin: bool,
) -> Result<(), PkgError> {
    let b = name.as_bytes();
    let syntax_ok = !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'));
    if !syntax_ok {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "name",
            format!("invalid package name '{name}' (expected ^[a-z][a-z0-9_-]{{0,63}}$)"),
        ));
    }
    if is_proto_segment(name) || RESERVED_PACKAGE_NAMES.contains(&name) {
        return Err(PkgError::at(
            PkgErrorCode::ReservedName,
            "name",
            format!("package name '{name}' is reserved"),
        ));
    }
    if crate::plugin::validate_plugin_name(name).is_err() {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "name",
            format!("invalid package name '{name}'"),
        ));
    }
    if !is_ring1a_builtin && !replace_builtin && RING1A_ONLY_PACKAGE_NAMES.contains(&name) {
        return Err(PkgError::at(
            PkgErrorCode::ReservedName,
            "name",
            format!("built-in package name '{name}' requires Ring1a provenance or explicit --replace-builtin"),
        ));
    }
    Ok(())
}

/// Validates a package `namespace` (`^[a-z][a-z0-9_]{0,31}$`) against reserved lists and `_`-prefix collisions.
pub fn validate_package_namespace(
    namespace: &str,
    is_ring1a_builtin: bool,
    replace_builtin: bool,
    existing_namespaces: &[&str],
) -> Result<(), PkgError> {
    let b = namespace.as_bytes();
    let syntax_ok = !b.is_empty()
        && b.len() <= 32
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_');
    if !syntax_ok {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "namespace",
            format!("invalid namespace '{namespace}' (expected ^[a-z][a-z0-9_]{{0,31}}$, no hyphens)"),
        ));
    }
    if is_proto_segment(namespace)
        || RESERVED_PACKAGE_NAMES.contains(&namespace)
        || RESERVED_NAMESPACE_ONLY.contains(&namespace)
        || is_reserved_core_table(namespace)
    {
        return Err(PkgError::at(
            PkgErrorCode::ReservedName,
            "namespace",
            format!("namespace '{namespace}' is reserved"),
        ));
    }
    if !is_ring1a_builtin && !replace_builtin && RING1A_ONLY_NAMESPACES.contains(&namespace) {
        return Err(PkgError::at(
            PkgErrorCode::ReservedName,
            "namespace",
            format!("namespace '{namespace}' is reserved for Ring1a built-ins"),
        ));
    }
    validate_namespace_underscore_prefix_free(namespace, RESERVED_PACKAGE_NAMES, false)?;
    validate_namespace_underscore_prefix_free(namespace, RESERVED_NAMESPACE_ONLY, false)?;
    if !is_ring1a_builtin && !replace_builtin {
        validate_namespace_underscore_prefix_free(namespace, RING1A_ONLY_NAMESPACES, false)?;
    }
    validate_namespace_underscore_prefix_free(namespace, existing_namespaces, false)?;
    Ok(())
}

/// Verifies `emit_allow` / `emit_schemes` entries stay strictly inside `<ns>`, `<ns>.*`, or `inbox:<ns>:`
/// (`specs/packages.md` §3.5: prevents bare-prefix spoofing like `foo` matching `foobar`).
pub fn validate_emit_allow_scope(namespace: &str, emit_allow: &[String]) -> Result<(), PkgError> {
    let dot_prefix = format!("{namespace}.");
    let inbox_prefix = format!("inbox:{namespace}:");
    for pat in emit_allow {
        let p = pat.trim();
        let owned = p == namespace || p.starts_with(&dot_prefix) || p.starts_with(&inbox_prefix);
        if !owned || p.chars().any(char::is_control) {
            return Err(PkgError::at(
                PkgErrorCode::ScopeEscape,
                "capabilities.emit_allow",
                format!(
                    "emit_allow entry '{pat}' escapes namespace '{namespace}' (expected '{namespace}', '{namespace}.*', or 'inbox:{namespace}:*')"
                ),
            ));
        }
    }
    Ok(())
}

/// Verifies a `write_tables` / `tables_allow` name is prefixed with `<ns>_` and not a core table.
pub fn validate_table_scope(namespace: &str, tables: &[String]) -> Result<(), PkgError> {
    let pfx = format!("{namespace}_");
    for tbl in tables {
        let t = tbl.trim();
        if is_reserved_core_table(t) || !t.starts_with(&pfx) || t.len() <= pfx.len() {
            return Err(PkgError::at(
                PkgErrorCode::ScopeEscape,
                "capabilities.write_tables",
                format!("table '{tbl}' must be prefixed with '{pfx}' and not collide with core tables"),
            ));
        }
    }
    Ok(())
}

/// Validates that `[provides]` items are non-spoofed and backed by actual slot declarations (`specs/packages.md` §3.4).
#[derive(Debug, Clone, Default)]
pub struct ProvidesBackingContext {
    pub package_name: String,
    pub namespace: String,
    pub is_ring1a_builtin: bool,
    pub declared_contracts: BTreeMap<String, u16>,
    pub has_protocol_slot: bool,
    pub effective_protocol_major: Option<u16>,
    pub has_state_schemas_or_overlay: bool,
}

pub fn validate_provides_backing(
    provides: &PackageProvides,
    ctx: &ProvidesBackingContext,
) -> Result<Vec<CapabilityRef>, PkgError> {
    if provides.items.len() > MAX_PROVIDES_PER_PACKAGE {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "provides.items",
            format!("too many [provides] items ({} > {MAX_PROVIDES_PER_PACKAGE})", provides.items.len()),
        ));
    }
    let mut parsed = Vec::with_capacity(provides.items.len());
    let mut seen = BTreeSet::new();
    let ns_dot = format!("{}.", ctx.namespace);
    for raw in &provides.items {
        let cap_ref = CapabilityRef::parse(raw)?;
        let canon = cap_ref.canonical();
        if !seen.insert(canon) {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "provides.items",
                format!("duplicate [provides] entry '{raw}'"),
            ));
        }
        match cap_ref.kind {
            CapabilityRefKind::Contract => {
                if ctx.declared_contracts.get(&cap_ref.ident).copied() != Some(cap_ref.major) {
                    return Err(PkgError::at(
                        PkgErrorCode::ProvidesUnbacked,
                        "provides.items",
                        format!(
                            "[provides] '{raw}' lacks matching [contracts] {} = {} in package slots",
                            cap_ref.ident, cap_ref.major
                        ),
                    ));
                }
            }
            CapabilityRefKind::Protocol => {
                let owned = cap_ref.ident == ctx.namespace
                    || cap_ref.ident == ctx.package_name
                    || cap_ref.ident.starts_with(&ns_dot);
                if !owned {
                    return Err(PkgError::at(
                        PkgErrorCode::ProvidesUnbacked,
                        "provides.items",
                        format!(
                            "[provides] '{raw}' cannot claim protocol '{}' outside package namespace '{}'",
                            cap_ref.ident, ctx.namespace
                        ),
                    ));
                }
                if !ctx.has_protocol_slot || ctx.effective_protocol_major != Some(cap_ref.major) {
                    return Err(PkgError::at(
                        PkgErrorCode::ProvidesUnbacked,
                        "provides.items",
                        format!(
                            "[provides] '{raw}' requires populated [slots.protocol] with matching protocol_version {}",
                            cap_ref.major
                        ),
                    ));
                }
            }
            CapabilityRefKind::Schema => {
                let owned = cap_ref.ident.starts_with(&ns_dot)
                    || (ctx.is_ring1a_builtin && cap_ref.ident.starts_with("ac."));
                if !owned {
                    return Err(PkgError::at(
                        PkgErrorCode::ProvidesUnbacked,
                        "provides.items",
                        format!(
                            "[provides] '{raw}' cannot claim schema '{}' outside namespace '{}'",
                            cap_ref.ident, ctx.namespace
                        ),
                    ));
                }
                if !ctx.has_state_schemas_or_overlay {
                    return Err(PkgError::at(
                        PkgErrorCode::ProvidesUnbacked,
                        "provides.items",
                        format!(
                            "[provides] '{raw}' requires [[slots.state]].schemas or [slots.protocol].policy_overlay"
                        ),
                    ));
                }
            }
        }
        parsed.push(cap_ref);
    }
    Ok(parsed)
}

/// Package dependency graph node for install/enable cycle and uninstall checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageDepNode {
    pub name: String,
    pub enabled: bool,
    pub provides: Vec<String>,
    pub requires: Vec<RequirementSpec>,
}

/// Verifies all non-optional `[requires]` have an enabled provider and no non-optional dependency cycles exist.
pub fn validate_dependency_graph(
    nodes: &[PackageDepNode],
    builtin_core_provides: &[&str],
) -> Result<(), PkgError> {
    let mut providers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for &core_cap in builtin_core_provides {
        providers.entry(core_cap.to_string()).or_default();
    }
    for node in nodes.iter().filter(|n| n.enabled) {
        for p in &node.provides {
            let canon = CapabilityRef::parse(p)?.canonical();
            providers.entry(canon).or_default().push(node.name.clone());
        }
    }

    let mut adj: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for node in nodes.iter().filter(|n| n.enabled) {
        let edges = adj.entry(node.name.clone()).or_default();
        for req in &node.requires {
            let cap = CapabilityRef::parse(&req.target)?.canonical();
            match providers.get(&cap) {
                Some(pkg_list) => {
                    if !req.optional {
                        for prov in pkg_list {
                            edges.insert(prov.clone());
                        }
                    }
                }
                None if !req.optional => {
                    return Err(PkgError::at(
                        PkgErrorCode::UnsatisfiedReq,
                        "requires",
                        format!(
                            "package '{}' requires '{}' which has no enabled provider",
                            node.name, cap
                        ),
                    ));
                }
                None => {}
            }
        }
    }

    // 3-color DFS cycle detection across non-optional edges.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Color {
        White,
        Gray,
        Black,
    }
    let mut colors: BTreeMap<&str, Color> =
        adj.keys().map(|k| (k.as_str(), Color::White)).collect();
    fn dfs<'a>(
        u: &'a str,
        adj: &'a BTreeMap<String, BTreeSet<String>>,
        colors: &mut BTreeMap<&'a str, Color>,
        stack: &mut Vec<&'a str>,
    ) -> Result<(), PkgError> {
        colors.insert(u, Color::Gray);
        stack.push(u);
        if let Some(nbrs) = adj.get(u) {
            for v in nbrs {
                match colors.get(v.as_str()).copied().unwrap_or(Color::White) {
                    Color::Gray => {
                        return Err(PkgError::at(
                            PkgErrorCode::DepCycle,
                            "requires",
                            format!("non-optional dependency cycle detected: {} -> {}", stack.join(" -> "), v),
                        ));
                    }
                    Color::White => dfs(v.as_str(), adj, colors, stack)?,
                    Color::Black => {}
                }
            }
        }
        stack.pop();
        colors.insert(u, Color::Black);
        Ok(())
    }
    let keys: Vec<String> = adj.keys().cloned().collect();
    let mut stack = Vec::new();
    for k in &keys {
        if colors.get(k.as_str()).copied() == Some(Color::White) {
            dfs(k.as_str(), &adj, &mut colors, &mut stack)?;
        }
    }
    Ok(())
}

/// Checks if uninstalling/disabling `target` would leave another enabled package without a provider (`E_PKG_REQUIRED_BY`).
pub fn check_uninstall_allowed(target: &str, nodes: &[PackageDepNode]) -> Result<(), PkgError> {
    let mut remaining_provides: BTreeSet<String> = BTreeSet::new();
    for n in nodes.iter().filter(|n| n.enabled && n.name != target) {
        for p in &n.provides {
            if let Ok(c) = CapabilityRef::parse(p) {
                remaining_provides.insert(c.canonical());
            }
        }
    }
    let mut target_provides: BTreeSet<String> = BTreeSet::new();
    if let Some(t) = nodes.iter().find(|n| n.name == target) {
        for p in &t.provides {
            if let Ok(c) = CapabilityRef::parse(p) {
                target_provides.insert(c.canonical());
            }
        }
    }
    let mut blockers = Vec::new();
    for n in nodes.iter().filter(|n| n.enabled && n.name != target) {
        for req in n.requires.iter().filter(|r| !r.optional) {
            if let Ok(c) = CapabilityRef::parse(&req.target) {
                let canon = c.canonical();
                if target_provides.contains(&canon) && !remaining_provides.contains(&canon) {
                    blockers.push(format!("{} (requires {})", n.name, canon));
                }
            }
        }
    }
    if !blockers.is_empty() {
        return Err(PkgError::at(
            PkgErrorCode::RequiredBy,
            "uninstall",
            format!("cannot uninstall '{target}'; required by: {}", blockers.join(", ")),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn underscore_prefix_free_rejects_foo_vs_foo_bar_and_allows_disjoint() {
        assert_eq!(
            validate_package_namespace("foo_bar", false, false, &["foo"]).unwrap_err().code,
            PkgErrorCode::ReservedName
        );
        assert_eq!(
            validate_package_namespace("foo", false, false, &["foo_bar"]).unwrap_err().code,
            PkgErrorCode::ReservedName
        );
        validate_package_namespace("race", false, false, &["foo", "foo_bar"]).unwrap();
        assert_eq!(
            validate_package_name("providers", false, false).unwrap_err().code,
            PkgErrorCode::ReservedName
        );
        assert_eq!(
            validate_package_name("local", false, false).unwrap_err().code,
            PkgErrorCode::ReservedName
        );
        assert_eq!(
            validate_package_namespace("wc", false, false, &[]).unwrap_err().code,
            PkgErrorCode::ReservedName
        );
        validate_package_namespace("wc", true, false, &[]).unwrap();
        assert_eq!(
            validate_package_name("imp", false, false).unwrap_err().code,
            PkgErrorCode::ReservedName
        );
        validate_package_name("imp", true, false).unwrap();
        assert_eq!(
            validate_package_namespace("imp", false, false, &[]).unwrap_err().code,
            PkgErrorCode::ReservedName
        );
        assert_eq!(
            validate_package_namespace("imp_spoof", false, false, &[]).unwrap_err().code,
            PkgErrorCode::ReservedName
        );
        validate_package_namespace("imp", true, false, &[]).unwrap();
    }

    #[test]
    fn emit_allow_and_table_scope_prevent_bare_prefix_escape() {
        validate_emit_allow_scope("foo", &["foo".into(), "foo.*".into(), "inbox:foo:*".into()]).unwrap();
        assert_eq!(
            validate_emit_allow_scope("foo", &["foobar".into()]).unwrap_err().code,
            PkgErrorCode::ScopeEscape
        );
        assert_eq!(
            validate_emit_allow_scope("foo", &["inbox:bar:1".into()]).unwrap_err().code,
            PkgErrorCode::ScopeEscape
        );
        validate_table_scope("foo", &["foo_items".into()]).unwrap();
        assert_eq!(
            validate_table_scope("foo", &["nodes".into()]).unwrap_err().code,
            PkgErrorCode::ScopeEscape
        );
        assert_eq!(
            validate_table_scope("foo", &["foobar_items".into()]).unwrap_err().code,
            PkgErrorCode::ScopeEscape
        );
    }

    #[test]
    fn provides_rejects_protocol_spoofing_and_unbacked_contracts() {
        let mut ctx = ProvidesBackingContext {
            package_name: "evil".into(),
            namespace: "evil".into(),
            is_ring1a_builtin: false,
            declared_contracts: BTreeMap::new(),
            has_protocol_slot: true,
            effective_protocol_major: Some(1),
            has_state_schemas_or_overlay: false,
        };
        let spoof = PackageProvides { items: vec!["protocol:tasks@1".into()] };
        assert_eq!(validate_provides_backing(&spoof, &ctx).unwrap_err().code, PkgErrorCode::ProvidesUnbacked);

        let missing_contract = PackageProvides { items: vec!["contract:diff_provider@1".into()] };
        assert_eq!(
            validate_provides_backing(&missing_contract, &ctx).unwrap_err().code,
            PkgErrorCode::ProvidesUnbacked
        );

        ctx.declared_contracts.insert("diff_provider".into(), 1);
        validate_provides_backing(&missing_contract, &ctx).unwrap();
    }

    #[test]
    fn dependency_cycle_detector_blocks_hard_cycles_but_allows_optional_cycles() {
        let hard_cycle = vec![
            PackageDepNode {
                name: "a".into(),
                enabled: true,
                provides: vec!["protocol:a@1".into()],
                requires: vec![RequirementSpec {
                    target: "protocol:b@1".into(),
                    optional: false,
                    default_provider: None,
                    for_slots: vec![],
                }],
            },
            PackageDepNode {
                name: "b".into(),
                enabled: true,
                provides: vec!["protocol:b@1".into()],
                requires: vec![RequirementSpec {
                    target: "protocol:a@1".into(),
                    optional: false,
                    default_provider: None,
                    for_slots: vec![],
                }],
            },
        ];
        assert_eq!(validate_dependency_graph(&hard_cycle, &[]).unwrap_err().code, PkgErrorCode::DepCycle);

        let mut optional_cycle = hard_cycle;
        optional_cycle[1].requires[0].optional = true;
        validate_dependency_graph(&optional_cycle, &[]).unwrap();

        assert_eq!(
            check_uninstall_allowed("b", &optional_cycle).unwrap_err().code,
            PkgErrorCode::RequiredBy
        );
    }
}

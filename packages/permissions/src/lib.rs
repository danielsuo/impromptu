//! L1-pure, `reqwest`-free permissions package (`packages/permissions/`,
//! `impromptu_permissions`, `protocol:permissions@1`).
//!
//! Owns the synchronous `(What, Where, When)` [`policy`] engine, the
//! kernel-enforced OS shell [`sandbox`], and the pure, Store-free
//! [`protocol::PermissionsProtocol`] slot.

// Only `sandbox::landlock_sys` uses `unsafe` on Linux (for Landlock syscalls
// and `CommandExt::pre_exec`); every sibling module stays
// `forbid(unsafe_code)` without introducing lint suppressions.
#![cfg_attr(not(target_os = "linux"), forbid(unsafe_code))]

#[forbid(unsafe_code)]
pub mod policy;
#[forbid(unsafe_code)]
pub mod protocol;
pub mod sandbox;

/// Embedded `packages/permissions/plugin.toml` manifest.
pub const PERMISSIONS_PLUGIN_TOML: &str = include_str!("../plugin.toml");

pub use policy::{
    ActionMatcher, AgentPermissionPolicy, PermissionRule, PermissionRuleMatch,
    PermissionRuleRequest, PermissionRulesDoc, RuleEffect, RuleLifetime, ScopeMatcher,
    ShellInvocation, ShellPermissionMatch,
};
pub use profile::{sandbox_profile_for_rule, EvalContext};
pub use protocol::{permission_tool_specs, PermissionsProtocol, PROTOCOL_MD, PROTOCOL_NAMESPACE};
pub use sandbox::{
    NetworkIsolation, SandboxAvailability, SandboxBackend, SandboxError, SandboxProfile,
    ShellSandboxStatus,
};

#[forbid(unsafe_code)]
mod profile {
    use crate::policy::{
        normalize_non_root_abs_path, ActionMatcher, PermissionRule, RuleEffect, ScopeMatcher,
    };
    use crate::sandbox::{sensitive_home_denylist, SandboxProfile};
    use impromptu_core::tool::DoorClass;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    /// Caller context used by [`sandbox_profile_for_rule`] to derive a
    /// fail-closed [`SandboxProfile`] from a matched [`PermissionRule`].
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct EvalContext {
        /// Effective working directory for the command, if known.
        pub cwd: Option<PathBuf>,
        /// Session workspace root, if known.
        pub workspace_root: Option<PathBuf>,
        /// Optional effective [`DoorClass`] of the evaluated request (for
        /// example from [`crate::policy::effective_permission_class`]).
        pub effective_class: Option<DoorClass>,
        /// Whether network egress is allowed (defaults to `false`, fail-closed).
        pub allow_network: bool,
        /// Additional paths denied for reading alongside
        /// [`sensitive_home_denylist`] when deriving a
        /// [`SandboxProfile::WriteScoped`] profile (not applied to
        /// [`SandboxProfile::ReadOnly`], which is strictly allowlist-based and
        /// has no negative carve-out field).
        pub extra_deny_read_paths: Vec<PathBuf>,
    }

    fn fail_closed_read_only() -> SandboxProfile {
        SandboxProfile::ReadOnly {
            allowed_read_roots: Vec::new(),
            allow_network: false,
        }
    }

    fn normalize_ctx_path(path: &Path) -> Option<PathBuf> {
        normalize_non_root_abs_path(path.to_str()?)
    }

    fn build_deny_read_paths(extra: &[PathBuf]) -> Vec<PathBuf> {
        let mut out = sensitive_home_denylist();
        for p in extra {
            if !out.contains(p) {
                out.push(p.clone());
            }
        }
        out
    }

    /// Derives the tightest [`SandboxProfile`] enforced for `rule` under `ctx`.
    ///
    /// - `Deny` rules, malformed/root path scopes, mismatched `Workspace`
    ///   scopes, and disjoint AND'd path scopes fail closed to an empty
    ///   offline [`SandboxProfile::ReadOnly`] (callers must still reject `Deny`
    ///   rules before spawning).
    /// - Read-only rules (or requests with `effective_class == Some(Read)`)
    ///   produce [`SandboxProfile::ReadOnly`] confined to the intersected rule
    ///   path scope, or to `ctx.workspace_root` / `ctx.cwd` when unscoped.
    /// - Rules with `PathPrefix` or `Workspace` scopes produce
    ///   [`SandboxProfile::WriteScoped`] over the intersected (narrowest) root,
    ///   even when `what` is wildcard (`Any` / empty).
    /// - Unscoped `TwoWay` / `ShellPrefix` rules (or requests with
    ///   `effective_class == Some(TwoWay)`) are confined to
    ///   `ctx.workspace_root`, failing closed to offline `ReadOnly` when no
    ///   valid non-root workspace root is present.
    /// - Unscoped `Any` / empty-`what` / `OneWay` / `ShellExact` / `Tool` allow
    ///   rules return [`SandboxProfile::Unsandboxed`].
    pub fn sandbox_profile_for_rule(rule: &PermissionRule, ctx: &EvalContext) -> SandboxProfile {
        if rule.effect == RuleEffect::Deny {
            return fail_closed_read_only();
        }

        let norm_ws = ctx.workspace_root.as_deref().and_then(normalize_ctx_path);
        let norm_cwd = ctx.cwd.as_deref().and_then(|cwd| {
            if cwd.is_absolute() {
                normalize_ctx_path(cwd)
            } else {
                norm_ws.as_ref().and_then(|ws| normalize_ctx_path(&ws.join(cwd)))
            }
        });

        let mut scoped_root: Option<PathBuf> = None;
        for scope in &rule.where_scopes {
            let (raw, is_workspace) = match scope {
                ScopeMatcher::PathPrefix(p) => (p.as_str(), false),
                ScopeMatcher::Workspace(ws) => (ws.as_str(), true),
                ScopeMatcher::Channel(_) | ScopeMatcher::Thread(_) => continue,
            };
            let Some(norm) = normalize_non_root_abs_path(raw) else {
                return fail_closed_read_only();
            };
            if is_workspace
                && ctx.workspace_root.is_some()
                && norm_ws.as_ref() != Some(&norm)
            {
                return fail_closed_read_only();
            }
            scoped_root = match scoped_root {
                None => Some(norm),
                Some(cur) if norm.starts_with(&cur) => Some(norm),
                Some(cur) if cur.starts_with(&norm) => Some(cur),
                Some(_) => return fail_closed_read_only(),
            };
        }

        let rule_is_read_only = !rule.what.is_empty()
            && rule
                .what
                .iter()
                .all(|m| matches!(m, ActionMatcher::Class(DoorClass::Read)));
        if rule_is_read_only || ctx.effective_class == Some(DoorClass::Read) {
            let allowed_read_roots = match scoped_root {
                Some(root) => vec![root],
                None => {
                    let mut roots = BTreeSet::new();
                    if let Some(ws) = norm_ws {
                        roots.insert(ws);
                    }
                    if let Some(cwd) = norm_cwd {
                        roots.insert(cwd);
                    }
                    roots.into_iter().collect()
                }
            };
            return SandboxProfile::ReadOnly {
                allowed_read_roots,
                allow_network: ctx.allow_network,
            };
        }

        if let Some(root) = scoped_root {
            return SandboxProfile::WriteScoped {
                writable_roots: vec![root],
                deny_read_paths: build_deny_read_paths(&ctx.extra_deny_read_paths),
                allow_network: ctx.allow_network,
            };
        }

        let rule_is_workspace_bounded = !rule.what.is_empty()
            && rule.what.iter().all(|m| {
                matches!(
                    m,
                    ActionMatcher::Class(DoorClass::Read | DoorClass::TwoWay)
                        | ActionMatcher::ShellPrefix(_)
                )
            });
        if rule_is_workspace_bounded || ctx.effective_class == Some(DoorClass::TwoWay) {
            return match norm_ws {
                Some(ws) => SandboxProfile::WriteScoped {
                    writable_roots: vec![ws],
                    deny_read_paths: build_deny_read_paths(&ctx.extra_deny_read_paths),
                    allow_network: ctx.allow_network,
                },
                None => SandboxProfile::ReadOnly {
                    allowed_read_roots: norm_cwd.into_iter().collect(),
                    allow_network: false,
                },
            };
        }

        SandboxProfile::Unsandboxed
    }
}

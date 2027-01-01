//! Thin re-export of the canonical [`impromptu_permissions::policy`] engine.
//!
//! All policy evaluation, rule persistence, and shell-command classification
//! live in `packages/permissions/src/policy.rs`.

pub use impromptu_permissions::policy::*;

/// Returns `true` when `tool_name` is a recognized shell-execution tool
/// identifier or title.
///
/// Delegates to [`impromptu_permissions::policy::is_known_shell_tool_name`].
/// The literal list inside this function body is temporarily retained (and
/// parity-checked against `KNOWN_SHELL_TOOL_NAMES`) because
/// `packages/swarm/ui/tests/thread_prompts.test.ts` parses string literals
/// directly from this file until the permissions UI moves to
/// `packages/permissions/ui/`.
pub fn is_known_shell_tool_name(tool_name: &str) -> bool {
    const PARITY_NAMES: &[&str] = &[
        "bash",
        "sh",
        "zsh",
        "shell",
        "run_shell",
        "run_command",
        "run_shell_command",
        "execute_command",
        "execute",
        "exec_command",
        "command_execution",
        "shell_command",
        "terminal",
        "run command",
        "run shell command",
        "execute command",
    ];
    debug_assert_eq!(PARITY_NAMES, impromptu_permissions::policy::KNOWN_SHELL_TOOL_NAMES);
    impromptu_permissions::policy::is_known_shell_tool_name(tool_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_tool_name_shim_matches_canonical_permissions_list() {
        for name in KNOWN_SHELL_TOOL_NAMES {
            assert!(is_known_shell_tool_name(name));
            assert!(is_known_shell_tool_name(&name.to_ascii_uppercase()));
        }
        assert!(!is_known_shell_tool_name("read_file"));
        assert_eq!(
            std::any::TypeId::of::<PermissionRule>(),
            std::any::TypeId::of::<impromptu_permissions::policy::PermissionRule>(),
        );
    }
}

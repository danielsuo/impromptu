# `packages/permissions` (`impromptu_permissions`)

L1-pure, `reqwest`-free v2 `Protocol` package (`protocol:permissions@1`)
providing Impromptu's unified permission policy engine, kernel-enforced OS
shell sandbox, and pure event-driven permission handshake. It depends only on
`impromptu_core` among workspace crates so both `agent/` and peer L2 packages
(such as `packages/shell/`) can share it with zero L2-to-L2 dependency edges.

## Modules

-   **`src/policy.rs`**: Synchronous `(What, Where, When)` policy engine
    (`PermissionRule`, `RuleEffect`, `ActionMatcher`, `ScopeMatcher`,
    `RuleLifetime`, `PermissionRulesDoc`, `AgentPermissionPolicy` including
    `AutoAllowAll`), strict `Deny > Allow` evaluation, human-provenance Store
    helpers for `policy:tool_access.rules`, `classify_shell_permission`, and
    the widened fail-closed `is_provably_read_only_shell_command` classifier.
-   **`src/sandbox.rs`**: Kernel-enforced OS shell sandbox (`SandboxProfile`,
    `SandboxBackend`, `SandboxAvailability`, `ShellSandboxStatus`,
    `wrap_shell_command`, `wrap_shell_command_with_backend`,
    `render_seatbelt_profile`) backed by Linux Landlock LSM with `bwrap`
    fallback and macOS Seatbelt SBPL. Always fails closed with
    `SandboxError::Unavailable` when a restricted profile cannot be enforced.
-   **`src/protocol.rs`**: Pure, Store-free `PermissionsProtocol` implementing
    `impromptu_core::protocol::Protocol` (`bind` + `on`) for
    `permission.requested`, `decision.answered`, and `permission.rule_revoked`,
    pinning `protocol/PROTOCOL.md` and declaring `permissions.{list,check,
    revoke,sandbox_status}` `ToolSpec`s in parity with `plugin.toml`.
-   **`src/lib.rs`**: Re-exports plus `EvalContext` and
    `sandbox_profile_for_rule(&PermissionRule, &EvalContext) -> SandboxProfile`.
-   **`ui/`** (`[slots.ui]`, `ui/plugin.toml`, `imp.module@1`): Inline Decision
    Card `(What, Where, When)` approval scope picker and `Allow & save` action
    reconciler (`ui/decision_card.ts`), Settings Permissions rule-manager panel
    (`ui/settings_panel.ts`), shared `policy:tool_access.rules` model/CAS
    helpers (`ui/policy.ts`), and `ui/permissions.css`, registered via the
    Document-scoped `PermissionsUiProvider` seam in
    `@imp/components/decision_commit` (`ui/index.ts`).

## Safety & Verification

Non-Linux builds enforce crate-wide `#![forbid(unsafe_code)]`. On Linux, every
sibling module enforces `#[forbid(unsafe_code)]`, confining documented `unsafe`
strictly to `sandbox::landlock_sys` (Landlock syscalls and
`CommandExt::pre_exec`).

Run the package verifier:

```bash
./packages/permissions/verifiers/verify.sh
```

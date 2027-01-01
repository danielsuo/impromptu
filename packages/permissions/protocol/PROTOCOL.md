# Permissions Protocol (`permissions@1`)

Default-enabled, fail-closed `Protocol` package for unified
`(What, Where, When)` permission rules, human-approved Decision Card
handshakes, and kernel-enforced OS shell sandboxing. `packages/permissions` is
a `reqwest`-free L1 substrate crate depending only on `impromptu_core`.

## 1. `bind` & Typed Tools

`PermissionsProtocol::bind()` returns the protocol-local `AgentId`, pins this
document as `pinned_instructions`, and exposes four typed `ToolSpec`s (kept in
parity with `plugin.toml`):

-   `permissions.list` (`read`): List persisted rules at
    `policy:tool_access.rules` and any `default_policy` override.
-   `permissions.check` (`read`): Evaluate a candidate tool or shell request
    against active rules and report its effective `DoorClass` and derived
    `SandboxProfile`.
-   `permissions.revoke` (`two_way`): Revoke a persisted rule by `rule_id`
    (human-only) and invalidate active session grants.
-   `permissions.sandbox_status` (`read`): Report the probed host OS sandbox
    backend (`landlock`, `bwrap`, `seatbelt`, or `unavailable`), fallback,
    Landlock ABI version, and `NetworkIsolation` level.

## 2. `on(event)` Handshake (Pure & Store-Free)

`PermissionsProtocol::on(&event)` performs zero I/O and parses every payload
strictly (`deny_unknown_fields`). Unknown event kinds, malformed payloads,
invalid identifiers, non-human decision/revocation senders, sender mismatches,
or invalid rules fail closed by returning no actions (`[]`) — never emitting a
grant or persisting a rule.

-   **`permission.requested`**: Requires `event.sender` to be either the
    canonical host/broker `store` principal or the exact matching
    `agent:<requester>` principal (rejecting missing senders, humans, and
    cross-agent spoofing so a peer cannot suspend another agent). Validates
    `request_id`, `requester` (`AgentId`), `session_id`, `tool_name`, `door`,
    and optional context fields (`command`, `scope`, `workspace_root`,
    `channel`, `thread_id`, `reason`, `expires_at_ms`). Emits:
    1.  `Action::Emit` on topic `permissions.decisions` with kind
        `permissions.decision_open` to open a durable Decision Card.
    2.  `Action::Send` to `requester` with kind `permissions.suspend` to
        suspend the waiting requester.
    3.  When `expires_at_ms` is present (must be `> 0`), `Action::Schedule`
        on topic `permissions.decisions` for timeout handling.
-   **`decision.answered`**: Requires `event.sender` to be a `human:<id>`
    principal matching any supplied `decided_by` and `rule.created_by`. If a
    `rule` is attached, its `effect` must match `decision` (`allow` or `deny`),
    and its shape must pass `PermissionRule` validation (`until` rules must
    also satisfy `expires_at_ms > now_ms` when `now_ms` is supplied). Emits:
    1.  For non-`once` rules only (`session`, `until`, `always`),
        `Action::Emit` on topic `permissions.rules` with kind
        `permissions.rule_persist`. Ephemeral `once` rules are never persisted.
    2.  `Action::Emit` on topic `permissions.grants` with kind
        `permissions.granted` or `permissions.denied` carrying the scoped
        grant or denial metadata.
    3.  `Action::Send` to `requester` with kind `permissions.resume` to wake
        and resume the waiting agent, automation, or tool.
-   **`permission.rule_revoked`**: Requires `event.sender` to be a
    `human:<id>` principal matching any supplied `revoked_by`, and a valid
    `rule_id`. Emits:
    1.  `Action::Emit` on topic `permissions.grants` with kind
        `permissions.grants_invalidated` (scoped to `rule_id` and optional
        `session_id`).
    2.  `Action::Send` with kind `permissions.grants_invalidated` to each
        unique `AgentId` listed in `affected_agents`.

## 3. Policy & Sandbox Invariants

-   **Precedence:** `Deny` rules always beat `Allow` rules and
    `auto_allow_all` (Turbo). `what[]` entries are OR'd (empty matches any);
    `where[]` entries are AND'd (empty matches everywhere).
-   **Human-only RBAC:** Durable rules live at `policy:tool_access.rules` with
    tags `kind:policy` and `policy:permission_rules`, capped at 256 entries, and
    require human ownership plus human `NodePut` provenance at the current
    version.
-   **Fail-closed OS sandbox:** `ReadOnly` and `WriteScoped` profiles are
    enforced via Linux Landlock (with `bwrap` fallback) or macOS Seatbelt.
    Callers must never execute unsandboxed when `wrap_shell_command` returns
    `SandboxError::Unavailable`.

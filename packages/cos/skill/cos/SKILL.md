---
name: cos
description: Author and validate opt-in Chief of Staff (packages/cos) cos.toml trigger and reducible-loop sidecars, dotted cos.* Store schemas, and staged-draft safety rules when contributing to or enabling protocol:cos@1.
tags: [impromptu, cos, protocol, loops, triggers, packages]
---

# Chief of Staff (`packages/cos`)

`packages/cos` is an opt-in (`default_enabled = false`) v2 package defining the
`protocol:cos@1` contract for event-driven triggers, bounded reducible loops,
commitments, and human-approved staged drafts.

## Contributing a `cos.toml` Sidecar

1.  Place a regular, non-symlink `cos.toml` (`schema_version = 1`, `<= 64 KiB`)
    beside your package's `package.toml` or `plugin.toml`. Do not add a `[cos]`
    key to `package.toml`, and do not self-assert a trust ring.
2.  In v2 packages, optionally declare `[[requires.entries]]` with
    `target = "protocol:cos@1"` and `optional = true` so your package stays
    usable when `packages/cos` is disabled.
3.  Emit events strictly inside your own `<ns>.*` namespace; never write
    `cos:*` nodes directly or depend on `impromptu_cos`.
4.  Keep every loop `default_enabled = false`, `acting_mode = "agent_self"`,
    `1..=16` reachable steps, `max_iterations` in `1..=1000`,
    `min_cooldown_ms >= 10_000`, and `max_event_hops` in `1..=4`.
5.  Keep the step graph reducible: back-edges may jump only to a strictly
    dominating `loop_header = true` step, with natural-loop nesting depth
    `<= 2` and no self-loops or multi-entry cycles.

## Safety Rules

-   **Read-only unattended steps:** `probe` steps must set `door = "read"`.
    `agent` steps must set `max_door = "read"` and `context_mode = "clear"`,
    never listing `stage_target_tool`, `run_shell_command`,
    `cron_trigger_upsert`, `edit_file`, `node_delete`, or `edge_delete` in
    `allowed_tools`.
-   **Staged outbound actions:** `actuate_draft` steps cannot be `entry` and
    must set `requires_human_approval = true` and `execution_door = "one_way"`,
    even when the underlying target tool is declared `two_way`.
-   **Draft isolation:** `cos.draft` nodes require `cos:draft:` IDs, enforce
    `sender_and_assignee_only` on `approver_principal`, and reject
    `untrusted_data` provenance writes.
-   **Tainted contributors:** `Ring3b` contributors and symlinked `cos.toml`
    files are rejected fail-closed with `E_TAINT_BLOCKED`.

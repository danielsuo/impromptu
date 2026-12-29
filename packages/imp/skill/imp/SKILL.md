---
name: imp
description: Inspect the active Impromptu triad, run isolated ephemeral preview state/ui/agent sandboxes with bounded TTL, and invoke Owner-gated update and package lifecycle tools when the optional packages/imp package is enabled.
tags: [impromptu, supervise, preview, self-update, packages]
---

# Optional `packages/imp` Lifecycle & Preview Tools

`packages/imp` is an optional, disabled-by-default v2 package exposing typed
`imp.*` tools governed by the active protocol, `DoorClass`, and RBAC
(`INV-UPD-11`). Disabling `imp` (or its `tool/control` slot) or uninstalling it
removes all `imp.*` tools cleanly.

## Tool Tiers

-   **`read` (zero host mutation):** `imp.status`, `imp.ps`, `imp.update_check`,
    `imp.pkg_list`.
-   **`two_way` (isolated previews):** `imp.start_state`, `imp.start_ui`,
    `imp.start_agent`, `imp.stop`. Always bind loopback ephemeral port `0` and
    an isolated data directory disjoint from all primary triad paths and ports.
    Every preview is tagged with `owner_principal` and a bounded TTL
    (`1..=3600` seconds, default `300`) and is reaped automatically on expiry.
-   **`two_way` (staging):** `imp.update_stage` builds/stages and
    canary-verifies a candidate slot without touching the live triad. Restricted
    to `Owner` or a trusted local protocol.
-   **`one_way` (`Owner`-only):** `imp.restart`, `imp.update_apply`,
    `imp.pkg_install`, `imp.pkg_uninstall`. Strictly require a verified human
    `Owner` principal plus `approval_ref` and canonical `params_sha256` from
    `<imp-confirm-gate>`.

## Safety Rules

1.  Never pass primary triad `state_dir`, `config_dir`, `store.db`, symlinks
    into them, or primary/fixed ports to `imp.start_*`; they fail closed.
2.  Start `imp.start_state` first, pass its returned loopback `url` as
    `store_url` to `imp.start_ui` or `imp.start_agent`, and call `imp.stop`
    when finished (only the preview's `owner_principal` or `Owner` may stop it).
3.  Keep `packages/imp` disabled on locked-down or shared hosts that should not
    grant agents preview-spawning authority.

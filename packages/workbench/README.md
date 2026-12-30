# `packages/workbench` (`Workbench`)

Minimal daily-driver Workbench plugin mounted as the canonical UI shell at `/`
(stripping any stale `?layout=mvp` bookmark query parameter on load). Depends
strictly on `impromptu_core` with zero sibling plugin imports.

## Surfaces (`packages/workbench/ui/`)

Workbench owns only shell chrome and the fallback `settings` page
(`specs/workbench.md` §7). Peer first-party, out-of-process, and asset plugins
declare their own pages via `[[ui.pages]]` (and `[[ui.blocks]]`) in
`plugin.toml`, discovered from inline `#imp-mvp-plugins`,
`GET /api/mvp/plugins`, and cached `snap:mvp_plugins`; disabling or omitting a
plugin removes its page, nav slot, routes, aliases, and `/slash` commands with
zero edits to `packages/workbench/`.

-   `ui/layouts/default.layout.json`: Declarative shell (`imp-shell`, passive
    `pane-topbar`, vertical `pane-rail`, `views` deck containing only the
    shell-owned `settings` pane, and active `pane-bottombar`). Enabled plugin
    `[[ui.pages]]` panes and `layout = "split"` master-detail decks mount
    dynamically.
-   `ui/pages.ts` & `ui/frame_host.ts`: Dynamic `[[ui.pages]]` registry,
    fail-closed descriptor validation, deterministic collision/default-priority
    resolution, and sandboxed `<imp-frame>` host for Ring 2 `mode = "frame"`
    pages (`mode = "module"` requires first-party Ring 1 trust).
-   `ui/shell.{ts,css}`: Layout/router mount runtime (shared
    `.imp-wb-page-split` `<imp-split>` hairline resize, collapsible
    `0 px`-at-idle detail pane, `/layout reset`), URL/history sync, SSE
    `store_event` live config/state sync, and decoupled plugin
    page/widget/chrome mounting (`registerWorkbenchPlugin`, `registerPlugin`,
    `registerPage`, `registerWidget`, `registerChromeSlot`,
    `setMentionCandidates`).
-   `ui/topbar.{ts,css}` (`workbench.topbar`): Passive `36 px` strip with calm
    context breadcrumb title and contextual status/action slots.
-   `ui/bottombar.{ts,css}` (`workbench.rail`, `workbench.bottombar`): Unified
    navigation driven by enabled `[[ui.pages]]` (collapsible vertical start rail
    at `>= 600 px`, expanded by default at `>= 1024 px`; icon-only bottom grid
    at `< 600 px` with `env(safe-area-inset-bottom)` that hides when
    `--imp-inset-kb > 0`) plus shell-owned `back`, `feedback`, `settings`, and
    the Omnibox host bar.
-   `ui/omnibox.{ts,css}` (`workbench.omnibox`): Deterministic Omni vs detail
    targeting (degrading cleanly to command/navigation mode when no plugin
    registers a `composer`), isolated 64-target drafts, `@mention`, `/`, `?`,
    `>`, and `#` providers, code-fence-safe mention extraction, durable offline
    outbox, and unified plugin-owned `[[ui.shortcuts]]` keymap (Workbench owns
    `Mod+Comma` (`Mod+,`), `Mod+Shift+f`, `Mod+Shift+p`, `Mod+p`, plus
    default-unbound `workbench.shortcuts.help`; `views` owns `Mod+1..9` and
    unbound slot 10 via `nav.switchSlot`) + live `[ui.shortcuts.plugins.<name>]`
    reload (legacy `[ui.shortcuts].bindings` compatible).
-   `ui/feedback.{ts,css}` (`workbench.feedback`): Silent pre-dialog
    secret-masked viewport capture, lazy-loaded `<imp-canvas-annotator>`,
    sanitized diagnostic context, and `POST /api/feedback` submission with toast
    receipt.
-   `ui/settings.{ts,css}` (`workbench.settings`): Rolled-up core and plugin
    Settings over `GET /api/settings`, `GET /api/settings/raw`, and
    `PATCH /api/settings` (6-layer provenance, sparse comment-preserving
    `Reset` + `Undo`, locked `env`/`cli` badges, opaque secrets, `one-way`
    `<imp-confirm-gate>`, reversible `Restart required` banner,
    `409 E_CONFIG_CHANGED` recovery, redacted raw TOML dialog, one-click
    **Pairing Mode** QR code + Tailscale HTTPS and paired-device management,
    **Harness & Model Providers** (`ui/provider_onboarding.ts`, with 7
    independent provider sections: Claude, Codex, Gemini, AGY, OpenCode, Muse,
    and Generic ACP), and the unified
    **Keyboard Shortcuts** editor grouped by owning plugin with press-to-record,
    `validateOnly` conflict preview, atomic `Swap`, `Unbind`, `Reset`, plugin
    jump links, and collapsed **Inactive plugin overrides**).

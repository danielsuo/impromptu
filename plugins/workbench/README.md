# `plugins/workbench` (`Workbench`)

Minimal daily-driver Workbench plugin mounted as the canonical UI shell at `/`
(stripping any stale `?layout=mvp` bookmark query parameter on load). Depends
strictly on `impromptu_core` and `impromptu_turn` with zero sibling plugin
imports.

## Surfaces (`plugins/workbench/ui/`)

- `ui/layouts/default.layout.json`: Declarative MVP shell (`imp-shell`, passive
  `pane-topbar`, 4-view `views` deck `[chat, quota, agents, settings]` with
  0-px-at-idle collapsible `pane-thread`, and active `pane-bottombar`).
- `ui/shell.{ts,css}`: Layout/router mount runtime (`<imp-split>` hairline
  resize, collapsible `0 px`-at-idle thread pane, `/layout reset`), URL/history
  sync, SSE `store_event` live config/thread sync, and decoupled plugin
  view/chrome slot mounting (`registerWorkbenchPlugin`, `registerPlugin`,
  `registerWidget`, `registerChromeSlot`, `setMentionCandidates`).
- `ui/topbar.{ts,css}` (`workbench.topbar`): Passive `36 px` strip with calm
  context title and `<= 2` icon-only top-right status slots (`quota`, `agents`).
- `ui/bottombar.{ts,css}` (`workbench.bottombar`): Active `48 px` bar with exact
  4 icon-only controls (`arrow-left` Back with `0 px` shift, `message-circle`
  Chat, centered Omnibox, `message-square-warning` Feedback, `settings`) and
  mobile `< 768 px` `repeat(4, 1fr)` `>= 44 px` strip with
  `env(safe-area-inset-bottom)` that hides and turns `inert` when
  `--imp-inset-kb > 0`.
- `ui/omnibox.{ts,css}` (`workbench.omnibox`): Deterministic Omni vs Thread
  targeting, isolated 64-target drafts, `@mention` & `/` command providers,
  code-fence-safe mention extraction, durable offline outbox, and strict
  3-shortcut default keymap (`Mod+Shift+f`, `Mod+Shift+p`, `Mod+p`) + live user
  `[ui.shortcuts].bindings` reload.
- `ui/feedback.{ts,css}` (`workbench.feedback`): Silent pre-dialog secret-masked
  viewport capture, lazy-loaded `<imp-canvas-annotator>`, sanitized diagnostic
  context, and `POST /api/feedback` submission with toast receipt.
- `ui/settings.{ts,css}` (`workbench.settings`): Rolled-up core and plugin
  Settings over `GET /api/settings`, `GET /api/settings/raw`, and
  `PATCH /api/settings` (6-layer provenance, sparse comment-preserving `Reset` +
  `Undo`, locked `env`/`cli` badges, opaque secrets, `one-way`
  `<imp-confirm-gate>`, reversible `Restart required` banner,
  `409 E_CONFIG_CHANGED` recovery, and redacted raw TOML dialog).

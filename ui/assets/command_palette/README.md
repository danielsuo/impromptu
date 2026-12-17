# Command Palette (`ui/assets/command_palette/`)

Modular TypeScript implementation of the floating Command Palette (`W['omni']`),
the extensible `window.IMP_COMMANDS` registry/provider API, and the
natural-language LLM fallback dispatcher.

## Files

-   `registry.ts`: Implements `CommandPaletteApi` (`window.IMP_COMMANDS`) —
    command/provider registration, prefix/substring scoring, active UI context
    extraction (`window`, `pane`, `selectedAgent`, `selectedModel`,
    `selectedNodeId`, `selectedProjectId`), and fallback dispatch orchestration.
-   `builtin_commands.ts`: Built-in providers for `[ui.commands]` config
    entries, slash commands (`/split`, `/window`, `/refresh`, `/save-window`,
    `/task`, `/inspect`), `:` tmux command execution (`split-window`,
    `select-layout`, `new-window`, etc.), window/view jumps (`>`, including
    `Projects`), agents (`@`), tags (`#`), and Store node quick-jumps.
-   `llm_fallback.ts`: Default fallback handler routing unrecognized
    natural-language queries to the selected agent (or online/default
    `role:lead`) via `POST /api/reply` with active UI context metadata, with an
    inline `agents.length === 0` pre-flight banner CTA to open Agent Manager.
-   `palette.ts`: Registers `W['omni']` onto `window.TMUX_WIDGETS`, hosts
    floating mode inside `<imp-popup>` (`createPopup`), and renders
    keyboard-navigable suggestions + LLM fallback rows.
-   `index.ts`: Binds `window.IMP_COMMANDS` and `window.IMP.commands`.
-   `dist/*.js`: `tsc`-generated scripts embedded by `ui/src/tmux_ui/assets.rs`
    (rebuild via `./ui/scripts/build_frontend.sh`).

## `window.IMP_COMMANDS` API

-   `registerCommand(cmd)`: Register or update a static `CommandItem`; returns
    an unregister function.
-   `unregisterCommand(id)`: Remove a registered command by ID.
-   `registerProvider(provider)`: Register a dynamic `CommandProvider`; returns
    an unregister function.
-   `unregisterProvider(id)`: Remove a registered provider by ID.
-   `listCommands(query?, tmuxCtx?)`: Resolve and score matching commands for
    `query`.
-   `runCommand(idOrQuery, tmuxCtx?)`: Execute a matching command by ID, alias,
    or prefix query.
-   `onFallback(handler)`: Register a custom natural-language fallback handler;
    returns an unregister function.
-   `runFallback(prompt, tmuxCtx?)`: Invoke custom or default LLM fallback
    directly.
-   `open()` / `close()` / `toggle()`: Control the floating Command Palette via
    `window.IMP_SHORTCUTS`.

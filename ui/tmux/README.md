# `impromptu_tmux` (`ui/tmux/`)

Minimal, domain-free tmux-style workspace layout engine
(`Session -> Window -> SplitNode -> Pane`), priority `EventQueue` +
multi-handler `on(pattern, priority, handler)` dispatch, and thin `axum`
HTTP+SSE flex-tree web shell.

## Core Model

- **State Hierarchy (`src/state.rs`)**:
    -   `TmuxState`: `sessions`, `active_session`, `popup`, `floating`, `bindings`
    -   `KeyBinding`: `{ chord, command, title? }` (opaque layout keybindings)
    - `Session`: `id`, `name`, `windows`, `active_window`
    - `Window`: `id`, `name`, `root: SplitNode`, `active_pane`, `zoomed_pane`,
    `layout: LayoutKind`, `params`
    - `SplitNode`: `Pane(Pane { id, title, kind, spec })` |
    `Split { dir, ratio, a, b }`
    - `Popup`: `{ title, kind, spec, width, height }`
-   **Verb-Only Mutation (`TmuxCmd`)**: `TmuxEngine` keeps `TmuxState` private
    and mutates it strictly through structural verbs (`new-session`,
    `switch-client`, `rename-session`, `kill-session`, `new-window`,
    `select-window`, `rename-window`, `kill-window`, `split-window`,
    `select-pane`, `resize-pane`, `select-layout`, `swap-pane`, `kill-pane`,
    `set-pane`, `set-pane-spec`, `display-popup`, `close-popup`,
    `display-floating`, `close-floating`, `display-message`, `clone-window`,
    `bind-key`, `unbind-key`),
    and loads declarative layouts via `TmuxEngine::from_script`.
- **Priority `EventQueue` & Multi-Handler Hooks (`src/queue.rs`, `src/lib.rs`)**:
  - `EventQueue` orders queued `Event`s by `(-priority, seq)` (FIFO within
    identical priority).
  - `event_matches(pattern, kind)` supports `"*"`, `"prefix.*"`, and exact
    event names.
  - `TmuxEngine::on(pattern, priority, handler)` registers multiple handlers per
    pattern (sorted by priority descending, registration order ascending), and
    `set_hook(pattern, priority, cmd_line)` registers declarative `TmuxCmd`
    hooks.
  - Handlers return `HookOutcome { cmds, events }` so workflows compose
    declaratively up to `max_dispatch_depth`.

## Thin Web Shell (`src/web.rs`, `assets/index.html`, `src/bin/tmux_ui.rs`)

- `GET /`: vanilla HTML/CSS/JS flex-tree workspace shell (zero WASM, zero
  bundler) with unified `<select>` styling (`--select-chev`, `appearance: none`,
  synchronized `:root` / `html[data-theme]` light/dark tokens).
- `GET /api/state`: `{ ok, state, events }`.
- `POST /api/cmd`: executes a JSON `TmuxCmd` or `{"cmd": "split-window -h"}` command string.
- `POST /api/event`: injects `{ kind, priority?, payload? }` into `EventQueue` and runs matching hooks.
- `GET /api/events`: SSE stream (`ready` and `update` events) with bounded
  exponential-backoff reconnect, visibility/online wake recovery, and `401`
  auth-status reload handling in `assets/index.html`.

Run locally:

```sh
cargo run -p impromptu_tmux --bin tmux-ui -- --bind 127.0.0.1 --port 7710
```

## Non-Goals (Enforced by `doctor.sh` `tmux-minimality`)

- Zero dependency on `imp`, `plugins/*`, `agent`, `swarm`, or `google` crates.
- Zero domain logic (no Store, Agents, Tasks, Skills, Models, Widgets, or PTY/terminal emulation).

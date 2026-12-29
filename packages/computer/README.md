# `packages/computer` (`impromptu_computer`)

Standalone, opt-in out-of-process computer-use plugin (`impromptu-computer`,
`distribution = "external-only"`, `default_enabled = false`) for driving
external browsers, isolated Linux virtual desktops, and (via the separately
gated, default-off `computer_host` group) native local macOS and Linux desktop
apps over `core::rpc` v1 with zero edits to `core/` or `imp/`. Impromptu's own
UI stays on WebMCP (`packages/store_http/src/server.rs` `/api/v1/relay/*`).

## Groups & Architecture

-   **`computer`** (`kind = "capability"`, `default_enabled = false`,
    `src/lib.rs`, `src/session.rs`):
    -   Backend-agnostic `DisplayBackend`, optional `AccessibilityBackend`,
        `NavigationBackend`, and `WindowBackend` traits (`src/backend.rs`), plus
        `HeldInputTracker` for LIFO release of pressed keys, mouse buttons, and
        modifiers on error, timeout, cancellation, pause/takeover, or close.
    -   `SessionManager` (`src/session.rs`): bounded concurrent sessions
        (`max_sessions`, default `4`), idle-TTL reaping (`idle_ttl_secs`,
        default `600`), `plugin/shutdown` teardown, and `active` / `paused` /
        `paused_by_user` / `takeover` / `closed` fencing (human takeover and
        physical-input yield block agent actions and captures, clear cached
        frames, and require a `human:*` caller to resume).
    -   Deterministic `0..=1000` coordinate mapper (`src/coords.rs`) handling
        HiDPI (`1x`, `2x`, fractional scaling), negative-origin secondary
        displays, and `computer_zoom` crop-relative coordinates. Out-of-range
        and non-finite values fail closed.
    -   Bounded raster pipeline (`src/imaging.rs`): `PngDecoder::with_limits`,
        aspect-preserving downscale, subtle cursor overlay, exact
        full-resolution `computer_zoom` crop, and `Part::InlineData` encoding
        (`png`, `webp`, `jpeg`).
    -   Direct CDP `browser` backend (`src/browser/`): built on
        `tokio-tungstenite`, `futures-util`, and `reqwest` (zero Node/npm,
        Playwright, or hand-rolled HTTP/WebSocket framing). Supports `isolated`
        (default ephemeral `0700` temp profile), `persistent` (named `0700`
        profile confined under `<state_dir>/computer/profiles/<slug>/`), and
        opt-in `attach` (detaches cleanly on close without issuing
        `Browser.close` or terminating the external browser). Managed Chromium
        children run in their own process group via
        `impromptu_core::child::ChildProcessGroup` (`process-wrap`) with
        scrubbed environments and are reaped on close, idle TTL, or shutdown.
    -   Isolated Linux virtual `desktop` backend (`src/desktop/`,
        `#[cfg(target_os = "linux")]`; non-Linux hosts compile cleanly and fail
        closed with `E_BACKEND_UNAVAILABLE` via `src/desktop/unsupported.rs`):
        -   Never reads or falls back to ambient `DISPLAY`, `WAYLAND_DISPLAY`,
            `XAUTHORITY`, or `~/.Xauthority` (attach mode uses them strictly as
            a fail-closed denylist). Every managed session gets a private `0700`
            `sun_path`-safe runtime dir, strictly allowlisted/scrubbed child
            env, and reverse-order `ChildProcessGroup` PGID teardown on close,
            idle TTL, or `plugin/shutdown`.
        -   `x11` (default): spawns `Xvfb :<N> -displayfd 1 -nolisten
            tcp -noreset -auth <0600 Xauthority>` on a high display number
            (`10000..=59999`) with a fresh CSPRNG 128-bit `MIT-MAGIC-COOKIE-1`
            written directly to disk (zero `xauth`/`xdotool` shell-outs, zero
            secrets in `argv`, never `-ac`). By default
            (`desktop_network_namespace = true`), wraps children in `bwrap` or
            `unshare` private user/mount/network namespaces bind-mounting
            `<session>/x11` onto `/tmp/.X11-unix` (failing closed when
            unavailable). Captures via bounded X11 `GetImage` (`ZPixmap`),
            injects input via `XTEST` (with reconnect-on-poisoned-stream for
            held-input release), and exposes `WindowBackend` (`list_windows` /
            `focus_window`).
        -   `wayland`: spawns a headless wlroots compositor (`sway`, `cage`, or
            a custom wlroots binary; `weston` is excluded because it lacks
            `zwlr_*`) under a private `0700` `XDG_RUNTIME_DIR`,
            drives a persistent `zwlr_virtual_pointer_manager_v1` client
            (failing closed if absent), captures via bounded `grim -t png -`,
            and injects keyboard input via `wtype` (piping `insert_text` over
            `stdin`, never `argv`).
        -   `container` (`mode = "attach"`): attaches detach-only to explicit
            `x11+unix:///abs/path`, `wayland+unix:///abs/path`, or DNS-pinned
            `x11://host:port` endpoints (plus optional confined
            `xauthority_path`) without killing the external server on close.
        -   Optional AT-SPI2 (`src/desktop/atspi.rs`): starts a private
            `dbus-daemon` + `at-spi2-registryd` bus when installed and queries
            it via bounded `busctl --json=short` for `@eN` snapshots and
            `ROLE_PASSWORD_TEXT` / `ROLE_FILE_CHOOSER` detection (degrading
            cleanly to pixel + zoom mode when absent).
-   **`computer_policy`** (`kind = "policy"`, `default_enabled = false`,
    `requires = ["computer"]`, `src/policy.rs`, `src/net_grants.rs`,
    `src/pruning.rs`): kept `default_enabled = false` alongside `computer` so
    `impromptu-computer` stays completely off until opted in; when `computer` is
    enabled without `computer_policy`, non-`list`/`status`/`close` operations
    fail closed with `E_POLICY_DISABLED` unless
    `plugins.computer.allow_without_policy = true` is explicitly set.
    -   URL scheme allowlist (`https://`, plus `http://` when
        `allow_http = true`; denies `file://`, `javascript:`, `data:`,
        `chrome://`, `devtools://`, and embedded userinfo).
    -   Two-phase DNS/IP SSRF guard and `allow_hosts` / `deny_hosts` matching
        (blocking cloud metadata, loopback, RFC1918, CGNAT, link-local, ULA,
        IPv4-mapped IPv6, NAT64, and 6to4 unless explicitly allowlisted),
        enforced on `tool.call`, CDP `Fetch.requestPaused` (including HTTP and
        JS redirects and `Content-Disposition: attachment`), and downloads.
    -   Read-only `net:<domain>` grant lookup against `tool_grants` via
        zero-SQLite L1 `impromptu_store` (`packages/services` remains sole
        owner/writer; deny always wins; unapproved public hosts return a
        `[computer_policy:network_blocked]` hint for
        `request_tool_access(action="net")`).
    -   Fail-closed sensitive-action gates for external CDP and container/VM
        display attach (`allow_attach = false`, `allow_attach_socket_dirs =
        []`), clipboard copy/cut/paste chords and desktop middle-button
        primary-selection paste (`allow_clipboard = false`), managed desktop app
        launches (`allow_desktop_apps = []`, shell wrappers rejected),
        password/credential/OTP/card inputs (`allow_credential_fields = false`),
        file uploads (`allow_file_uploads = false`), and unattended downloads
        (`allow_downloads = false`).
    -   Prompt-injection containment (`src/framing.rs`): wraps accessibility
        snapshots in CSPRNG-nonced `<untrusted_computer nonce="...">` tags,
        redacts credential input values, scrubs URL userinfo/queries/fragments,
        and stamps monotonic `StatePatch { tainted: Some(true) }` on `tool.done`
        for external/untrusted observations. Note that `ToolPolicy` clamps a
        tainted turn to `DoorClass::Read` tools at runtime.
    -   Rolling screenshot pruning (`src/pruning.rs`): on `step.start`
        (`state = "meta"` -> `compact: true` -> `context/compact` over OOP RPC,
        or direct `StatePatch::replace_messages` in-process), replaces older
        `Part::InlineData` frames on `computer_*` tool results past
        `keep_last_screenshots` (default `3`) with compact `Part::Text`
        receipts while preserving `ToolCall`/`ToolResult` pairing and
        unrelated user-uploaded or non-`computer_*` images.

-   **`computer_host`** (`kind = "capability"`, `default_enabled = false`,
    `requires = ["computer", "computer_policy"]`, `src/host/`): enabling
    `computer` never grants `computer_host`, and `allow_without_policy` never
    bypasses `computer_policy` for host sessions. Rejects both `proc://`
    (`HelloParams.host.is_subagent` / `spawn_depth > 0`) and `inproc://`
    (`trusted["spawn_id"]`) subagents with `E_SUBAGENT_FORBIDDEN`.
    -   **One-way human-approved open:** `computer_host_open`
        (`DoorClass::OneWay`) opens scoped host sessions (`window` default,
        `display`, or `all_displays`); `computer_session(open, backend="host")`
        is always rejected. Non-human callers must present a single-use
        human-resolved Store `decision_request` `approval_id` verified against
        the canonical challenge digest, closed 17-key (+ optional validated
        `handles`) body, `version == 2`, `decision.requested`/
        `decision.resolved` events, and a `0600`
        `<state_dir>/computer/consumed_approvals.json` replay ledger.
    -   **Shared safety core**
        (`src/host/{scope,coords,contention,ax,probe}.rs`):
        fail-closed `allow_apps`/`deny_apps` and window-title scoping,
        non-overridable denylist for keychains, password managers, OS
        auth/TCC/portal dialogs, screen lockers, System Settings security
        panes, and Impromptu Workbench, Secure Event Input refusal, atomic
        pre-input and pre/post-capture focus checks plus topmost-window pointer
        hit-testing (zero ambient capture; `wait_settle` never screenshots),
        Retina/fractional/Cocoa-to-Quartz and negative-origin multi-monitor
        mapping with `E_STALE_FRAME` zoom checks, physical-input contention
        yield (`>= 12 px` pointer, button/scroll, keypress, or `Mod+Period`) to
        `paused_by_user` with cancel-safe LIFO release of only actually-sent
        synthetic inputs, `computer/host_stop` + `ControlAction::Revoke`, and
        bounded `idle_pause_secs` (default `60`) / `idle_close_secs` (default
        `300`).
    -   **macOS (`#[cfg(target_os = "macos")]`, `src/host/macos.rs`):**
        non-prompting `CGPreflightScreenCaptureAccess`, `AXIsProcessTrusted`,
        and `CGPreflightListenEventAccess` preflight; `ScreenCaptureKit`
        (`SCScreenshotManager`, macOS 14.0+) capture (ignoring single-window
        shadows/global clip and excluding built-in plus operator-denied windows
        on display captures); `CGEvent` input tagged with a per-session
        `kCGEventSourceUserData` cookie + key-probed session `CGEventTap`
        (listen-only with Input Monitoring, non-modifying pass-through with
        Accessibility); `IsSecureEventInputEnabled`; and bounded `AXUIElement`
        `@eN` tree (never reading `AXValue` on credential fields).
    -   **Linux (`#[cfg(target_os = "linux")]`, `src/host/linux.rs`):**
        explicit local Unix X11 (reusing `X11Driver`, stable atom-named RandR
        1.5 monitors, `XTEST`, `XInput2` passive raw-event tap, and
        `QueryPointer` drift check; remote-desktop keypresses injected via
        `XTEST` share the untagged virtual device, so use Workbench `Mod+Period`
        or `computer/host_stop`) and explicit local Wayland (reusing
        `WaylandDriver` + `grim -o` + `wtype`, non-interactive
        `xdg-desktop-portal` probing, Sway/i3 IPC focus/hit-test scoping, and
        default-`true` `require_global_input_tap` failing closed with
        `E_BACKEND_UNAVAILABLE`), plus optional PID-first, window-scoped host
        AT-SPI2. Other OSes fail closed via `src/host/unsupported.rs`.

## Canonical Tools, RPCs & Live Watch UI

-   `computer_session` (`two_way`): `open`, `close`, `list`, `status`, `pause`,
    `takeover`, `resume`, `list_windows`, `focus_window`.
-   `computer_host_open` (`one_way`, `computer_host` group only): open a scoped
    native macOS or Linux host-desktop session.
-   `computer_snapshot` (`read`): bounded `@eN` accessibility tree snapshot.
-   `computer_screenshot` (`read`): downscaled inline screenshot (optional
    `display_id` on `host` sessions).
-   `computer_zoom` (`read`): full-resolution normalized crop returning
    `zoom_id`.
-   `computer_act` (`two_way`): `click`, `double_click`, `triple_click`,
    `right_click`, `move`, `drag`, `scroll`, `type`, `key`, `wait` by `ref` or
    normalized `0..=1000` `(x, y)` in `screen` or `zoom` space.
-   `computer_navigate` (`two_way`): `goto`, `back`, `forward`, `reload`,
    `list_tabs`, `new_tab`, `switch_tab`, `close_tab`.
-   Extra RPCs: `context/compact`, `computer/sessions`, `computer/control`
    (incl. `revoke`), `computer/frame`, `computer/a11y`,
    `computer/takeover_input`, `computer/host_stop`, `computer/setup_probe`
    (wired to declarative `[setup]` in `plugin.toml`).
-   **Live Watch & Zero-Leak Human Takeover UI (`ui/`, `CU-5`):**
    -   Mounts strictly as a sandboxed `imp.frame@1` / `mode = "frame"` view
        (`?view=computer` or `/computer`, `nav = "none"`, opaque `null`
        origin, zero `imp.module@1` main-frame execution) backed by a
        store-scoped `0700`/`0600` per-session Unix rendezvous socket
        (`src/rendezvous.rs`) and `owner_human`-scoped `/live/*` frame
        capabilities.
    -   Supports instant pause/stop, manual SSO/2FA human takeover (forwarding
        pointer, scroll, and key events directly to `browser`/`desktop`
        sessions with zero keystroke logging in DOM, action logs, server logs,
        or Store), host physical-HID handoff, accessibility-tree/action-log
        inspection, and host-sealed `<imp-confirm-gate>` approvals.
    -   Plugin-owned keyboard shortcuts (rebindable in Settings): `Mod+Period`
        (pause & release inputs), `Mod+Shift+e` (toggle takeover/resume),
        `Mod+Shift+x` (confirm & stop session), `i` (toggle inspector drawer),
        and `r` (refresh live frame).

## Standalone OSS `imp` Installation & Enabling

All three groups (`computer`, `computer_policy`, `computer_host`) ship
`default_enabled = false`. For standalone OSS `imp` (where `packages/computer`
is distributed `external-only`), build and install `impromptu-computer` onto
your `PATH` first:

```bash
cargo install --path packages/computer --locked
# or build in-tree and place target/release/impromptu-computer on PATH:
cargo build --release -p impromptu_computer --bin impromptu-computer
```

Then register `packages/computer` in `[plugins].paths` (for standalone `imp`)
and explicitly enable `computer` + `computer_policy`. **Important:**
`PluginPolicyConfig::grant_manifest` defaults to `false`, so set
`grant_manifest = true` (or explicit
`allow = ["tools", "events.blocking", "widgets"]`) on `[plugins.computer]` so
blocking policy callbacks (`events.blocking`) and the sandboxed Watch UI
(`widgets`) are not silently stripped:

```toml
[plugins]
# Required for standalone OSS `imp`; omit when the host bundles `computer` in-process.
paths = ["/path/to/impromptu/packages/computer"]

[plugins.computer]
enabled = true
grant_manifest = true
# Equivalent explicit grant instead of grant_manifest = true:
# allow = ["tools", "events.blocking", "widgets"]

[plugins.computer_policy]
enabled = true
allow_hosts = ["example.com"]
```

Run `imp plugin setup computer` (or inspect `computer/setup_probe` in Settings)
to check optional Chromium, `Xvfb`/`bwrap`, Wayland (`sway`/`cage`, `grim`,
`wtype`), and `busctl` readiness.

### Optional: Native Host-Desktop Control (`computer_host`)

Leave `computer_host` disabled unless you explicitly want scoped local macOS or
Linux host-desktop control. Enabling `computer` never enables `computer_host`,
and subagents are always refused with `E_SUBAGENT_FORBIDDEN`:

```toml
[plugins.computer_host]
enabled = true
allow_apps = ["com.apple.TextEdit"] # explicit app IDs (no wildcards)
```

Every non-human `computer_host_open` (`DoorClass::OneWay`) call requires a
single-use human-approved Store decision, and any physical pointer/key input or
`Mod+Period` immediately yields control back to the human.

### Optional: Gemini Native `computer_use` Adapter

When using `packages/gemini` alongside all six canonical `computer_*` tools, you
can opt into Gemini's native `computerUse` wire declaration (translating
predefined `0..=1000` calls onto canonical `computer_*` tools while preserving
`safety_decision` and `approval_id`):

```toml
[plugins.gemini]
computer_use = true
# Optional knobs:
# computer_use_hybrid_tools = true                  # keep computer_snapshot / computer_zoom alongside native computerUse
# computer_use_environment = "ENVIRONMENT_BROWSER"  # or "ENVIRONMENT_UNSPECIFIED"
# computer_use_search_url_template = "https://example.com/search?q={query}"
```

## Verification

Run the plugin verifier (live Chromium and `Xvfb` subtests run automatically
when installed; set `IMP_REQUIRE_CDP=1` and/or `IMP_REQUIRE_XVFB=1` to fail if
absent):

```bash
./packages/computer/verifiers/verify.sh
```

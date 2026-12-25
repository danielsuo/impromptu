# `plugins/computer` (`impromptu_computer`)

Standalone, opt-in out-of-process computer-use plugin (`impromptu-computer`,
`distribution = "external-only"`, `default_enabled = false`) for driving
external browsers and future desktop targets over `core::rpc` v1 with zero
edits to `core/` or `imp/`. Impromptu's own UI stays on WebMCP
(`ui/src/api_ui_drive.rs`).

## Groups & Architecture

-   **`computer`** (`kind = "capability"`, `default_enabled = false`,
    `src/lib.rs`, `src/session.rs`):
    -   Backend-agnostic `DisplayBackend`, optional `AccessibilityBackend`, and
        optional `NavigationBackend` traits (`src/backend.rs`), plus
        `HeldInputTracker` for LIFO release of pressed keys, mouse buttons, and
        modifiers on error, timeout, cancellation, pause/takeover, or close.
    -   `SessionManager` (`src/session.rs`): bounded concurrent sessions
        (`max_sessions`, default `4`), idle-TTL reaping (`idle_ttl_secs`,
        default `600`), `plugin/shutdown` teardown, and `active` / `paused` /
        `takeover` / `closed` fencing (human takeover blocks agent actions and
        captures, clears cached frames, and requires a `human:*` caller to
        resume).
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
        zero-SQLite L1 `impromptu_store` (`plugins/services` remains sole
        owner/writer; deny always wins; unapproved public hosts return a
        `[computer_policy:network_blocked]` hint for
        `request_tool_access(action="net")`).
    -   Fail-closed sensitive-action gates for external CDP attach
        (`allow_attach = false`), password/credential/OTP/card inputs
        (`allow_credential_fields = false`), file uploads
        (`allow_file_uploads = false`), and unattended downloads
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

## Canonical Tools & RPCs

-   `computer_session` (`two_way`): `open`, `close`, `list`, `status`, `pause`,
    `takeover`, `resume`.
-   `computer_snapshot` (`read`): bounded `@eN` accessibility tree snapshot.
-   `computer_screenshot` (`read`): downscaled inline screenshot.
-   `computer_zoom` (`read`): full-resolution normalized crop returning
    `zoom_id`.
-   `computer_act` (`two_way`): `click`, `double_click`, `triple_click`,
    `right_click`, `move`, `drag`, `scroll`, `type`, `key`, `wait` by `ref` or
    normalized `0..=1000` `(x, y)` in `screen` or `zoom` space.
-   `computer_navigate` (`two_way`): `goto`, `back`, `forward`, `reload`,
    `list_tabs`, `new_tab`, `switch_tab`, `close_tab`.
-   Extra RPCs: `context/compact`, `computer/sessions`, `computer/control`.

## Enabling & Verification

```toml
[plugins.computer]
enabled = true

[plugins.computer_policy]
enabled = true
allow_hosts = ["example.com"]
```

Run the plugin verifier (live Chromium subtests run automatically when a
Chromium/Chrome binary is present; set `IMP_REQUIRE_CDP=1` to fail if absent):

```bash
./plugins/computer/verifiers/verify.sh
```

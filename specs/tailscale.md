---
title: Tailscale Private HTTPS Access & Phone Onboarding
status: active
summary: Private Tailscale HTTPS setup, Rex UX analysis, and phone onboarding.
updated: 2026-12-30
---

# Tailscale Private HTTPS Access & Phone Onboarding

Architecture, security, and end-to-end UX specification for exposing a
self-hosted Impromptu instance over a user's private Tailscale network (tailnet)
and connecting a phone — either as an installed Progressive Web App (PWA) or
through the native iOS and Android companion app — with zero open firewall
ports, zero public internet exposure by default, zero embedded VPN daemon in
Impromptu, and **zero lines of code in `core/`**.

Status: **Active** — M1–M2 shipped (`imp up --tailscale`, `imp pair`,
Workbench Remote Access & Pairing Mode); grounds the design in a primary-source
audit of Rex's Tailscale and phone-pairing flow (§1), preserves the initial
baseline audit (§2), and defines the security contract, host setup, phone
onboarding, edge-case handling, verification plan, and M0–M3 rollout (§3–§8).
Remaining items marked `[planned]` are proposed and not yet shipped.

Pair with [`concentric-trust-rings.md`](./concentric-trust-rings.md),
[`mobile-native.md`](./mobile-native.md), [`offline.md`](./offline.md),
[`web.md`](./web.md), [`meta-muse.md`](./meta-muse.md),
[`trust.md`](./trust.md), and
[`self-hosting-tiers.md`](./self-hosting-tiers.md).

--------------------------------------------------------------------------------

## Executive Summary

1.  **Host `tailscale serve`, not embedded `tsnet`:** Impromptu keeps `imp ui`
    bound to loopback (`127.0.0.1:7700`) and configures the host's installed
    `tailscale` daemon via
    `tailscale serve --bg --https=443 http://127.0.0.1:7700` to publish
    `https://<host>.<tailnet>.ts.net` with an automatic, publicly trusted Let's
    Encrypt certificate. Unlike Rex (a Go binary embedding `tsnet` on desktop,
    server, and iOS), Impromptu serves standard browser PWAs alongside native
    mobile apps and keeps its Rust binary free of a bundled VPN stack and
    third-party relay fleet.
2.  **Adopt Rex's best UX, adapt its trust model:** Adopt Rex's opt-in remote
    posture, separation of Tailscale sign-in from serving (`off` vs. sign-out),
    HTTPS-certificate-readiness gate before showing a QR code, actionable
    state-by-state diagnostics with direct admin-console links, hard rejection
    of `Tailscale-Funnel-Request`, non-`argv` secret handling, and one-scan
    mobile entry. Adapt away from embedded `tsnet`, accountless Tailcat DERP
    relays, and address-only QR codes: Impromptu enforces per-device pairing on
    top of tailnet transport so multi-user tailnets and co-located local
    processes stay fail-closed.
3.  **Fail-closed two-layer security:** Layer 1 is WireGuard-encrypted tailnet
    transport terminated by `tailscale serve` (Funnel off and rejected at the
    HTTP boundary via `Tailscale-Funnel-Request` unless explicitly opted in for
    scoped public connectors). Layer 2 is Impromptu's `Store`-isolated
    `<auth_dir>/devices.db` per-device authentication (`clients/web/src/device_auth.rs`)
    with `[ui].trusted_proxies` pinning (`clients/web/src/auth.rs`). Over TCP loopback,
    `Tailscale-User-*` headers are never trusted as sole authentication;
    optional passwordless Tailscale identity mode (M3) requires a dedicated Unix
    domain socket with peer-UID verification matching `tailscaled`.
4.  **One QR code for both PWA and native companion:** Once Tailscale HTTPS is
    verified live, `imp pair` (or `imp up --tailscale --pair` and Workbench
    Settings) renders a QR code for
    `https://<host>.<tailnet>.ts.net/pair#code=<one-time-secret>` plus an
    8-character short code (`K7M4-P9Q2`). The URL fragment never crosses the
    wire or enters logs; the `/pair` page lets stock phone cameras either sign
    in to the mobile browser/PWA (setting a revocable per-device
    `HttpOnly; Secure; SameSite=Lax` cookie) or hand off the unconsumed token to
    the native app via `impromptu://pair?v=1&...`, while the in-app scanner
    accepts both formats directly.

--------------------------------------------------------------------------------

## 1. Primary-Source Examination of Rex's Flow

### 1.1 Evidence Inspected & Observation Boundaries

Every statement about Rex below is verified against primary sources inspected on
`2026-12-22` from a Linux x86\_64 workstation:

-   **Rex Linux server/CLI binaries:** Official release tarballs from
    `https://blob.superlogical.com/download/rex/{stable,preview}/latest/rex-linux-amd64.tar.gz`
    — `rex 1.0.1` (commit `fd6318a2a8b1aeb29f554dc25d55aaaa8febbdb0`, built
    `2026-12-03T16:21:45Z`, API revision `31`) and `rex 1.1.0-preview.3` (commit
    `1e625b63678f34ed0d18abe8de2cce6bd3308c30`, built `2026-12-22T22:58:35Z`,
    API revision `65`). Inspected `rex --help`,
    `rex server {run,start,status, install,device-policy,tailscale} --help`,
    `rex server tailscale {on,off, login,logout,rename,pair} --help`,
    `rex login-server --help`, `rex hosts add --help`, live JSON Schema output
    from `rex api describe server.{status,whoami,pairing.open}` against an
    ephemeral local Unix-socket instance, and embedded diagnostic/header
    strings.
-   **Packaging metadata:** Homebrew cask `rex-app` (`1.0.1,2429`, macOS
    Sequoia+, bundling
    `Rex.app/Contents/Helpers/Rex Server.rex/Contents/MacOS/rex` and
    `com.superlogical.rex.server.*` launchd label; Linux distributes the
    headless `rex` server/CLI binary and `xterm-rex` terminfo).
-   **Official Superlogical Rex documentation & changelog:** Markdown sources at
    `https://www.superlogical.com/rex/docs/` (`linux/remote-access.md`,
    `linux/server-modes.md`, `linux/login-server.md`, `linux/installation.md`,
    `server/device-policy.md`, `security/privacy.md`,
    `security/post-quantum.md`, `reference/cli.md`, `reference/api.md`,
    `reference/events.md`, `reference/mac-settings.md`,
    `reference/mac-actions.md`, `reference/ios-settings.md`,
    `reference/ios-actions.md`) and `https://www.superlogical.com/rex/changelog`
    (through `Rex Server 1.1.0-preview.3`, `Rex for iOS 1.0.4` build `2509`, and
    `Rex for Mac 1.0.2-preview.1`).
-   **Observation boundary:** `Rex.app` (macOS GUI) and `Rex for iOS` cannot be
    executed on Linux. Their exact settings hierarchy, command-palette action
    IDs, onboarding controls, and status transitions are cited from the official
    reference pages and release notes above; exact visual layout, copy on
    undocumented modal dialogs, and iOS App Store deep-link mechanics (such as
    whether `rex://pair` also uses Apple Universal Links) were not directly
    observed and are not inferred.

### 1.2 Rex's Server-Side Tailscale & Remote-Access Modes

By default, Rex Server listens strictly locally (Unix socket under
`$XDG_RUNTIME_DIR/rex` with mode `0600` on Linux/FreeBSD/macOS; owner-only named
pipe on Windows) and makes zero outbound connections (`linux/remote-access.md`,
`security/privacy.md`). Rex has no application-layer token or password auth yet
— it explicitly documents that it identifies callers strictly by connection
transport (`linux/remote-access.md`, `linux/login-server.md`). For remote and
phone access, Rex offers three Tailscale modes plus an accountless pairing
fallback:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Rex Mode | Invocation / Setup | Address & TLS | Caller Identity & Default Admission |
|---|---|---|---|
| **1. Built-in Tailscale (`tsnet`)** | `rex server start --tailscale` or `rex server tailscale on` (`server.tailscale.enable`), or macOS *Settings -> Server -> Tailscale -> Serve over Tailscale*. Extracted into helper binary `rex-net-tailscale` in `1.1.0-preview.1`. | `https://<hostname>.<tailnet>.ts.net` (default hostname `rex`; Let's Encrypt cert over Tailscale; hybrid `X25519MLKEM768` TLS + ML-KEM-768 WireGuard). Requires MagicDNS + HTTPS certs. Host needs no `tailscale` installed. | Peer identity from embedded `tsnet` (`principal.kind = "tailscale"`, `user_id`, `login_name`, `node`, `tags`). Admits **only the enrolling Tailscale user** by default; `--allow-tailnet-members` widens to ACL-admitted tailnet members (required with `--advertise-tag tag:NAME`, since tagged nodes have no owner). |
| **2. Host Tailscale Serve** | `--extra-listen tailnet-serve:///run/rex/serve.sock` + `sudo tailscale serve --bg --https=443 unix:/run/rex/serve.sock` (systemd drop-in with `After=`/`Requires=tailscaled.service`; optional `rex.socket` activation; NixOS defaults Serve port to `7297` to avoid clobbering `:443`). Refused on Windows. | `https://<machine>.<tailnet>.ts.net` (or `:7297`). Host `tailscaled` terminates TLS; Rex makes zero outbound connections. | Verifies connecting socket peer matches `tailscaled`'s UID (`DaemonUID` / `SO_PEERCRED`), requires single-IP `X-Forwarded-For`, reads `Tailscale-User-Login` / LocalAPI `WhoIs`, and **rejects `Tailscale-Funnel-Request`** (`"Funnel requests are not accepted"`). Owner-only by default (checked per request so boot-before-login and account switches work); `--tailnet-allow-identified` widens. Tagged clients cannot connect via Serve. Rex warns never to use `unix://` for a Serve socket (which would authenticate every caller as `tailscaled`/root). |
| **3. Direct Tailnet Address** | `--extra-listen tailnet://:7297` (uses host `tailscaled` LocalAPI `WhoIs`; `--tailscaled-socket PATH` override). | `http://<machine>.<tailnet>.ts.net:7297` (HTTP inside WireGuard; no TLS cert needed). | LocalAPI `WhoIs` (supports tagged devices such as CI runners). Owner-only by default; `--tailnet-allow-identified` widens. |
| **4. Accountless Pairing (Tailcat fallback)** | `server.pairing.{open,confirm,reject,close,remove}` (extracted into `rex-net-pair` in `1.1.0-preview.1`); macOS onboarding *"I Don't Have Tailscale"* (`1.0.2-preview.1`). | Direct UDP (UPnP/NAT-PMP/PCP) or Tailscale-operated DERP relays fetched hourly from `https://relays.superlogical.com/v1/relays.json` (TCP 443 / UDP 3478); WireGuard + PSK. No Tailscale account or tailnet. | `rex://pair?a=<b64url>&n=<name>&t=<token>` QR/link (5-min `open_until` window, single-use token, never logged or returned by `server.status`). Phone displays a 6-digit code; host owner verifies match and approves `device_id` (`nodekey:<64hex>`) via `server.pairing.confirm`. Revocable via `server.pairing.remove` (drops live connections; shuts down relay links when zero devices remain). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Additional Rex server mechanisms verified from the binary and reference pages:

-   **Local-socket-only control plane:** Every
    `server.tailscale.{enable, disable,login,logout,rename}` and
    `server.pairing.*` RPC is accepted **only** over the local Unix socket or
    Windows named pipe; calls arriving over TCP, Tailscale, or pairing fail with
    HTTP `403` (`reference/api.md`).
-   **Tailscale state machine (`server.status` schema):** `tailscale.state`
    transitions through `disabled` -> `starting` -> `needs_login` (exposing
    `auth_url`) -> `needs_machine_approval` -> `running`, plus a nested
    `tailscale.https` object with `state: "pending" | "available"` and `url`
    (populated only once the TLS certificate is issued and `dns_name` is known).
    Live transitions stream over `tailscale_status_changed` events.
-   **Sign-in vs. serving separation:** `rex server tailscale off`
    (`server.tailscale.disable`) closes active tailnet connections while keeping
    sessions alive and preserving the enrolled node login for instant re-enable;
    `rex server tailscale logout` forgets the node identity. `rename NAME`
    validates a single RFC 1123 DNS label (1–63 ASCII `[a-zA-Z0-9-]`, no
    leading/trailing hyphen) and renames live without re-auth.
-   **Secret & prerequisite hygiene:** Headless enrollment uses
    `--auth-key-file FILE` (or `-` for `stdin`), explicitly refusing raw auth
    keys in `argv` (*"because it would be visible in the process list"*), and
    never logs or persists the key. Headscale / custom control planes use
    `--control-url URL` with isolated saved logins per control URL. Missing
    tailnet prerequisites emit exact remediation strings pointing to
    `https://login.tailscale.com/admin/dns` for both MagicDNS and HTTPS
    Certificates (*"Turn them on (it's free) under DNS -> HTTPS Certificates"*).
    Startup also warns when interface MTU is below ~1360 bytes.
-   **Multi-user login server & enterprise device policy:** On shared Linux or
    FreeBSD hosts, `rex login-server` maps `tailscale:<email>`,
    `tailscale:tag:<name>`, and `tailscale:*` principals in
    `/etc/rex/accounts.jsonc` (empty = deny-all; `SIGHUP` reload immediately
    drops revoked connections) to per-user OS servers (`linux/login-server.md`).
    Administrators can lock down remote features via root-owned
    `device-policy.jsonc`, macOS MDM profile (`RexDevicePolicy`), or Windows
    HKLM registry (`allow_remote_access`, `allow_tailscale`, `allow_pairing`,
    `allow_anonymous`, `websocket_origins`, `minimum_version`), hot-applied
    without restart and failing closed (all remote features disabled) on invalid
    JSON or non-root write permissions (`server/device-policy.md`).

### 1.3 Rex's End-to-End Desktop -> Phone UX Flow

1.  **Host discovery & iOS app install (Rex for Mac):** First-run Onboarding
    includes a dedicated *iPhone and iPad* step, mirrored in *Settings -> Remote
    Hosts -> Install Rex on Other Devices -> Use on iOS and iPadOS* (button *Set
    Up…*), showing a QR code to download Rex from the App Store, followed by
    *Pair…* (and an *"I Don't Have Tailscale"* branch entering the Tailcat
    `rex://pair` flow). Command palette also exposes *Pair Device with QR Code…*
    (`client.pair_device`).
2.  **Host Tailscale enablement:** In *Settings -> Server -> Tailscale* (or
    headless `rex server tailscale on`), the user sets an optional preferred
    hostname, tags, and control server, keeps *Limit access to your Tailscale
    account* enabled by default, and signs in via the `auth_url` link. Native
    macOS system notifications fire only on actionable transitions (*Tailscale
    sign-in* when an active login is lost — with *Sign In* and *Turn Off*
    buttons — *Tailscale device approval*, and *Tailscale failures*, suppressing
    noisy startup notifications).
3.  **Certificate-gated QR presentation:** *Settings -> Server -> Pair from
    Another Device* (and headless `rex server tailscale pair`) tracks serving
    progress and blocks QR display until `tailscale.https.state == "available"`
    (returning `tailscale HTTPS is not ready yet (try again in a few seconds)`
    while pending so phones never hit TLS timeouts). The Tailscale QR encodes
    **only** the `https://<hostname>.<tailnet>.ts.net` address — zero secret —
    alongside a *Copy URL* button, a *Retry* button on error, and paging across
    *This Mac* and saved remote hosts (`rex server tailscale pair --help`,
    changelog `1.0.0` and `1.0.1`).
4.  **Phone onboarding (Rex for iOS):**
    -   *Scanning & deep links:* User scans from *Add Remote Host…*
        (`client.host.add`), directly from the iOS Camera app (`1.0.4`), or
        opens/pastes a URL or `rex://pair` link (pasting skips camera permission
        prompts). Scanning the App Store QR inside the pairing scanner shows a
        targeted message directing the user to the pairing QR (`1.0.1`).
    -   *Tailscale join without switching apps:* Rex for iOS embeds its own
        Tailscale node (*Settings -> Tailscale*, off until signed in). When
        adding an unreachable tailnet host, the Add Host sheet presents an
        inline *Sign In* button (opening Tailscale auth in an in-app browser,
        with *Advanced Configuration* for preferred hostname, Headscale *Control
        Server*, and *Use This Device's VPN* to tunnel through another active
        VPN/proxy), then resumes host connection automatically (`1.0.0`). Users
        already running the system Tailscale iOS app can also connect directly
        without signing in to built-in Tailscale.
    -   *Edge-case states surfaced inline on iOS:* Distinct status labels
        (*Connecting…*, *Signing In…*, *Needs Approval*, *Sign-In Expired*),
        Tailnet Lock lockout detection with a one-tap *Copy* command to approve
        the node (`1.0.2`), flow-log enforcement prompt offering to toggle *Send
        Logs to Tailscale* (off by default, `1.0.1`), bare-hostname port probing
        (`https:443` and `https:7297`, then `http:7297`), auto-filled server
        name and suggested host icon (`1.0.4`), compressed terminal/image
        streams over cellular/Tailscale (`0.1.1`), automatic background-resume
        reconnection without flashing transient reconnect banners (`0.1.1`), and
        an optional *Settings -> Developer Mode -> Network Diagnostics* overlay
        (`1.0.1`, `1.0.4`).

### 1.4 Lessons Adopted vs. Adapted for Impromptu

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Rex Design Choice | Decision | Impromptu Rationale |
|---|---|---|
| Local-only default listener; Tailscale strictly opt-in; zero telemetry | **Adopt** | Matches `clients/web/src/lib.rs` (`127.0.0.1:7700`) and opt-in `imp up --tailscale`. |
| Extract Tailscale out of core (`rex-net-tailscale`); server stays up if Tailscale fails | **Adopt** | `0 LOC` in `core/`; `imp ui` runs independently of `tailscaled` and never blocks boot on VPN state. |
| Hard-reject `Tailscale-Funnel-Request` on Serve listeners | **Adopt** | Prevents accidental public exposure even if an operator runs `tailscale funnel` instead of `tailscale serve`. |
| Distinguish `unix://` from `tailnet-serve://` (verify `tailscaled` peer UID before trusting identity headers) | **Adopt** | Over TCP `127.0.0.1`, `Tailscale-User-*` is advisory only; M3 identity auth requires a dedicated Unix socket + `tailscaled` UID check. |
| Separate serving on/off from Tailscale sign-out | **Adopt** | `imp down --tailscale-off` removes only Impromptu's Serve mapping, keeping `tailscaled` signed in and `imp ui` running. |
| Block QR code until HTTPS cert is issued (`https.state == "available"`) | **Adopt** | Eliminates first-scan TLS timeouts while Let's Encrypt issues the node's initial `*.ts.net` certificate. |
| State-by-state diagnostics (`NeedsLogin`, `NeedsMachineAuth`, Tailnet Lock, MagicDNS/HTTPS off, port conflict) with exact URLs/commands | **Adopt** | Turns every host and phone failure mode (§5) into a single copy-pasteable fix. |
| Never accept secrets in `argv` or log pairing URLs; restrict pairing start to trusted local/owner callers | **Adopt** | Preserves zero-secret-in-`argv`/history/logs and `devices.db` SHA-256-only storage. |
| Support stock Camera app scanning, paste without camera prompt, wrong-QR detection, and auto-filled host label | **Adopt** | Unified `/pair#code=...` QR + `impromptu://pair?v=1&...` handoff + 8-char code covers Camera, browser, and in-app scanner. |
| Non-clobbering HTTPS port selection (e.g. alternate port when `:443` is busy) | **Adopt** | Default `--https-port 443` for clean URLs, detect existing non-Impromptu `:443` mappings, and offer `--https-port 8443` or `--set-path`. |
| Embed `tsnet` inside server and iOS app binaries | **Adapt** | Use the host's `tailscale` CLI (`tailscale serve`) and official Tailscale mobile app: avoids bundling a Go/WireGuard stack into Rust/Capacitor, keeps one tailnet node per host, and works identically for Safari/Chrome PWAs (which cannot use an app-embedded `tsnet`). Revisit as a standalone out-of-process helper only if user demand justifies it (§8). |
| Address-only Tailscale QR with zero app-layer credential | **Adapt** | Impromptu already ships revocable per-device auth (`clients/web/src/device_auth.rs`). Pairing via one-time fragment/URI code + 8-char short code takes one scan while protecting multi-user tailnets, shared hosts, and per-device scopes (`owner` vs. `read_only`). |
| Accountless Tailcat DERP relay pairing (`relays.superlogical.com`) | **Adapt (Non-goal)** | Impromptu is self-hosted OSS with no vendor relay agreement; users without Tailscale use LAN, Caddy, Cloudflare Tunnel, or WireGuard (`mobile-native.md` §4.3). |
| Enterprise MDM `device-policy.jsonc` / HKLM lockdown | **Adapt (Defer)** | Not needed for personal/team OSS M0–M3; operators control exposure declaratively in `0600` `config.toml` (`[ui]`). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 2. Impromptu Baseline & MECE Spec Boundaries

### 2.1 Spec Ownership Boundaries

-   **`specs/tailscale.md` (this spec):** Private tailnet transport setup via
    `tailscale serve`, fail-closed Funnel and `Tailscale-User-*` header
    boundary, `imp up --tailscale` CLI and Workbench Remote Access
    status/pairing UX, unified browser/PWA + native phone onboarding over
    Tailscale, and Tailscale-specific failure and roaming recovery.
-   **[`mobile-native.md`](./mobile-native.md):** Public iOS/Android Capacitor
    shell (`clients/mobile/`), Zone A/Zone B isolation, `/.well-known/impromptu` wire
    schema, `<auth_dir>/devices.db` token lifecycle, `ImpHost` bridge, stateless
    HPKE push relay, and App Store / Google Play compliance.
-   **[`offline.md`](./offline.md):** Client-side IndexedDB read-through cache,
    causal outbox (`client_op_id`), and reconnect replay used identically across
    Wi-Fi, cellular, and Tailscale transitions.
-   **[`web.md`](./web.md):** Agent **outbound** HTTP and shell egress
    governance (`packages/web` `[planned]`, `web_policy`). Strictly orthogonal
    to
    inbound operator access: enabling Tailscale never loosens agent egress or
    SSRF rules, and private/reserved IP blocking continues to deny agent fetches
    to `127.0.0.1`, Tailscale IPv4 CGNAT (`100.64.0.0/10`, including Quad100
    `100.100.100.100`), Tailscale IPv6 ULA (`fd7a:115c:a1e0::/48` within
    `fc00::/7`), and `tailscaled`'s LocalAPI Unix socket.
-   **[`meta-muse.md`](./meta-muse.md):** Public-internet cloud-agent connector
    access (including explicit, path-scoped Tailscale Funnel for connector
    routes only while keeping the interactive Workbench private).
-   **[`concentric-trust-rings.md`](./concentric-trust-rings.md):** Inward-only
    four-ring placement (`Ring 0` `core/` untouched; `Ring 1` `clients/web/` handles
    vendor-neutral proxy/auth guards; `imp/` composition root owns thin
    `imp up --tailscale` and `imp pair` CLIs via `UiBackend`; `Ring 2` 3P
    plugins stay sandboxed in `<imp-frame>` (`/api/frame/{cap}`) with zero token
    or `tailscaled` access; `Ring 3a` `~/.config/impromptu/config.toml` holds
    operator `[ui]` policy, never overridable by `Ring 3b` workspace files).

### 2.2 Verified Repository Baseline & Concrete Gaps

Checked directly against the repository on `2026-12-22`:

-   **Already shipped:**
    -   `clients/web/src/lib.rs`, `clients/web/src/static_host.rs` &
        `state/http/src/server.rs`: Defaults to `bind = "127.0.0.1"`,
        `port = 7700`, `device_auth = true` (on loopback, so `imp pair` and
        Settings Pairing Mode work out of the box), `trusted_proxies = []`;
        serves
        unauthenticated `GET /.well-known/impromptu`, `GET /api/hello`,
        `GET /healthz`, `GET /readyz`, and installable PWA assets
        (`/manifest.webmanifest`, `/sw.js`, `/apple-touch-icon.png`,
        `/icon-{192,512,512-maskable}.png`, `/favicon.{svg,ico}`).
    -   `clients/web/src/auth.rs` & `clients/web/src/settings.rs`: `trusted_proxy_middleware`
        validates immediate TCP peer IP against `[ui].trusted_proxies` CIDRs,
        strips `X-Forwarded-*`, `Forwarded`, `X-Real-IP`, and
        `PROXY_USER_HEADERS` from untrusted peers, resolves client IP from
        trusted `X-Forwarded-For` for rate limiting, sets `; Secure` on session
        cookies behind trusted HTTPS proxies, and enforces same-host `Origin` in
        `csrf_origin_middleware` (`is_allowed_origin_host` honors trusted
        `X-Forwarded-Host` and blocks remote `Origin: https://localhost`).
    -   `clients/web/src/device_auth.rs`: `Store`-isolated `0600` `<auth_dir>/devices.db`
        storing only domain-separated SHA-256 digests;
        `POST /api/auth/pair/{start,exchange}`,
        `POST /api/auth/{token,session}`, `GET|DELETE /api/auth/devices*`;
        `impromptu://pair?v=1&url=...&code=...` plus an 8-char Crockford Base32
        short code (300 s default TTL, 5-attempt burn, 900 s access/session TTL,
        30-day rotating refresh token with 10 s grace, `owner` and `read_only`
        scopes, 2 s SSE revocation enforcement).
    -   `clients/mobile/` & `clients/mobile/ios/`: Zone A TypeScript shell + native iOS host
        (configurable `IMP_BUNDLE_IDENTIFIER`, e.g. `dev.impromptu.app`, custom
        scheme `impromptu://`, `QRScannerViewController.swift`,
        `SSOAuthController.swift`). `clients/mobile/src/discovery.ts` (and
        `clients/mobile/ios/Sources/ImpromptuIOSCore/ServerURL.swift`) classifies
        `*.ts.net` and `*.beta.tailscale.net` (`tailscale_dns`) plus
        `100.64.0.0/10` and `fd7a:115c:a1e0::/48` (`tailscale_cgnat`) and
        rejects cleartext `http://` on all four forms with an
        `imp up --tailscale` + `imp pair` hint; Zone A (with `ImpromptuURI`)
        accepts both `impromptu://pair?v=1&...` and `https://.../pair#code=...`
        pairing links, and Zone A holds unconsumed codes strictly in memory on a
        Tailscale-unreachable **Retry** / **Cancel** card.
-   **Shipped M0 + M1 CLI & installer (`install.sh`, `tools/scripts/install.sh`,
    `imp/src/cli/{pair,setup,setup_tailscale}.rs`):** Opt-in `--with-service`,
    `--with-tailscale`, `--https-port`, and `--pair` installer flags;
    `imp up [--setup|--service|--tailscale|--no-tailscale|--https-port|--pair]`
    and `imp down [--uninstall-service|--tailscale-off]` (with `imp status` for
    read-only inspection; replacing the retired `imp setup` subcommand) with
    loopback-bind &
    foreign-port preflight, full §5 diagnostics, fail-closed Funnel/conflict
    checks, `--set-path` subpath preservation, zero-clobber `0600` `[ui]`
    convergence, and bounded HTTPS cert-readiness gating; and `imp pair
    [--read-only | --ttl | --label | --url | --native-qr | --qr | --no-qr |
    --no-wait | --open | --json]`
    (printing a terminal QR code by default in text mode) plus `--list`,
    `--revoke <ID>`, and `--revoke-all` delegating offline `devices.db` and QR
    helpers through `UiBackend`.
-   **Concrete gaps closed by M1–M3 of this spec:**
    1.  *Unauthenticated loopback-behind-Serve trap (closed in M1):* Previously,
        when `imp ui` bound `127.0.0.1:7700` without auth
        (`device_auth = false`,
        `auth_token = None`, `trusted_proxies = []`), `is_auth_required` was
        `false`, while browser mutations failed `csrf_origin_middleware` because
        `X-Forwarded-Host` is stripped without `trusted_proxies`. Today
        `[ui].device_auth` defaults to `true` on loopback, and
        `imp up --tailscale` converges `0600` `[ui]` (`device_auth`,
        `auth_token`, `trusted_proxies`, `public_url`) before invoking
        `tailscale serve`.
    2.  *Runtime Funnel guard & `Tailscale-User-*` stripping (shipped in M1):*
        `clients/web/src/auth.rs` and `clients/web/src/tailscale.rs` reject
        `Tailscale-Funnel-Request` with `403` before route dispatch (unless
        `[ui].allow_funnel = true` and a canonicalized segment-boundary prefix
        in `[ui].funnel_allow_paths` matches; `/` and `/api/auth/*` stay
        blocked), strip `Tailscale-User-*` and `Tailscale-Headers-Info` from
        untrusted peers and Funnel requests, drop malformed/control-character
        values on trusted peers, and record trusted `Tailscale-User-Login` only
        as advisory `tailscale_login` device metadata.
    3.  *Browser/PWA device pairing & `/pair` handoff (shipped in M1):*
        `PairStartOutput` returns `web_pair_url` (`<base>/pair#code=<qr_code>`
        for `https://` and loopback `http://`) alongside `qr_uri`;
        `clients/web/src/tailscale.rs` serves `GET /pair` and `POST /api/auth/pair/web`
        (issuing a 30-day revocable `imp_ui_device` cookie), and `LOGIN_HTML`
        accepts 8-character pairing codes (`K7M4-P9Q2`) when
        `device_auth = true`.
    4.  *`imp pair` CLI (shipped in M1) & Workbench Remote Access panel (shipped
        in M2):* `POST /api/auth/pair/start`, read-only
        `GET /api/auth/remote-access`, zero-dep ISO/IEC 18004 QR helpers
        (`encode_qr`, `render_qr_terminal`), offline `DeviceAuthStore` helpers,
        and `imp pair` (`--list`, `--revoke`) ship across `clients/web/src/{tailscale,
        device_auth}.rs` and `imp/src/cli/pair.rs`; Workbench *Settings ->
        Remote Access* (`packages/workbench/ui/settings.{ts,css}`) wires the
        read-only status row, unified `/pair#code=` Connect Phone QR dialog,
        and compact Paired Devices list on top.
    5.  *Mobile Tailscale classification & retry (shipped in M2):*
        `clients/mobile/src/{discovery,pairing,controller,app}.ts` and
        `ServerURL.swift` now classify `fd7a:115c:a1e0::/48` and
        `*.beta.tailscale.net` as Tailscale, parse unified `/pair#code=` links
        alongside `impromptu://pair?v=1&...`, and surface the in-memory
        Tailscale-unreachable retry card.

--------------------------------------------------------------------------------

## 3. Security & Trust-Ring Model

### 3.1 Topology & Two-Layer Defense

```text
  Phone (PWA or Mobile App)            Host (macOS or Linux, Ring 3a operator)
  +------------------------+           +-------------------------------------------+
  | Tailscale iOS/Android  | WireGuard | host Tailscale daemon (Serve, Funnel OFF) |
  | Safari / Chrome /      | + TLS 1.3 |   https://<host>.<tailnet>.ts.net:443     |
  | Impromptu Companion    |==========>|     |  HTTP (127.0.0.1, X-Forwarded-*,    |
  +------------------------+ (direct   |     |  Tailscale-User-*; NO Funnel hdr)   |
                              or DERP) |     v                                     |
                                       | imp ui (127.0.0.1:7700, device_auth=true) |
                                       |   -> Funnel guard -> trusted_proxies      |
                                       |   -> auth_middleware (devices.db, 0600)   |
                                       |   -> csrf_origin_middleware -> routes     |
                                       +-------------------------------------------+
```

### 3.2 Mandatory Security Invariants

1.  **Loopback-only listener (`127.0.0.1` / `::1`):** `imp up --tailscale`
    never sets `bind = "0.0.0.0"`, never binds `100.x.y.z` directly, never
    passes `--allow-remote`, and never exposes `imp serve` (`packages/net`) or
    the `Store` Unix socket. Even if the host joins an untrusted café Wi-Fi
    LAN, zero TCP ports are reachable outside loopback except through
    `tailscaled`'s authenticated WireGuard interface.
2.  **Tailscale Funnel disabled & fail-closed at two layers:**
    -   *Setup & status layer:* `imp up --tailscale` invokes only
        `tailscale serve`, never `tailscale funnel`, and inspects
        `tailscale serve status --json` to fail closed if `AllowFunnel` is
        `true` for the target listener (unless `[ui].allow_funnel = true`).
    -   *HTTP middleware layer (`clients/web/src/auth.rs`, `clients/web/src/tailscale.rs`,
        shipped):* Before `sanitize_forwarded_headers` runs, reject any request
        containing a `Tailscale-Funnel-Request` header (regardless of value or
        peer IP) with `403 Forbidden` when `[ui].allow_funnel` (default `false`)
        is off. When `[ui].allow_funnel = true` (for cloud connectors per
        [`meta-muse.md`](./meta-muse.md) §2.2), require non-empty
        `[ui].funnel_allow_paths` (e.g.
        `["/.well-known/", "/api/v1/connector/", "/mcp"]`), matched strictly on
        canonicalized path-segment boundaries (rejecting `..`, empty segments,
        and percent-encoded dot/slash segments such as `%2e%2e`, so `"/mcp"`
        never matches `"/mcp-admin"`), and still return `403` on `/`,
        `/api/auth`, `/api/auth/*` (even under a broader prefix), and all other
        Workbench routes.
3.  **Fail-closed auth before tailnet exposure:** `imp up --tailscale` ensures
    `[ui].device_auth = true` (unless `[ui].auth_token` is already configured),
    `[ui].trusted_proxies = ["127.0.0.1/32", "::1/128"]` (preserving any
    existing operator CIDRs), and
    `[ui].public_url = "https://<dns_name>[:<https_port>][<base_path>]"` before
    enabling `tailscale serve`. Enabling Serve against an unauthenticated
    `imp ui` is refused unless the already-shipped
    `[ui].allow_unauthenticated = true` is explicitly set in `config.toml`, with
    a loud multi-user-tailnet warning. Note that because
    `[ui].device_auth = true` enables auth on the listener, the operator's local
    desktop browser on `http://127.0.0.1:7700` also pairs once (via
    `imp pair --open`, setting a durable per-device cookie), which
    simultaneously blocks unauthenticated local processes on the same machine
    from reading `imp ui`.
4.  **Single-user vs. multi-user tailnets & `Tailscale-User-*` rules:**
    -   Add `tailscale-user-login`, `tailscale-user-name`,
        `tailscale-user-profile-pic`, and `tailscale-headers-info` to
        `PROXY_USER_HEADERS` (`clients/web/src/auth.rs`) so untrusted peers always have
        them stripped, and drop control-character or malformed values on trusted
        peers.
    -   *Default mode (M1, TCP loopback):* `Tailscale-User-Login` is **never**
        sufficient for authentication, because any local UID on the host can
        connect to `127.0.0.1:7700` and spoof headers, and on a shared/org
        tailnet any ACL-permitted member can reach `tailscale serve`. Access
        requires a paired device credential (`owner` or `read_only` scope in
        `devices.db`) or `[ui].auth_token`. Trusted `Tailscale-User-Login` is
        recorded only as advisory audit metadata on pairing exchange and device
        activity (never overriding `Caller`). Operators on shared tailnets can
        additionally restrict network reachability via Tailscale ACLs/grants
        (e.g. `src: ["autogroup:self"]`).
    -   *Opt-in Tailscale identity mode (M3, Unix socket only):* Operators who
        want zero-code sign-in mapped from Tailscale logins may set
        `[ui.tailscale] identity_auth = true`,
        `serve_socket = "<runtime>/tailscale-serve.sock"`, and
        `allow_users = ["alice@example.com"]` (with optional
        `read_only_users = [...]`) `[planned: M3]`. `imp ui` accepts
        `Tailscale-User-Login` for auth **strictly** on `serve_socket` after
        verifying via `SO_PEERCRED` (Linux) / `LOCAL_PEERCRED` (macOS) that the
        peer UID owns `tailscaled`, requiring single-IP `X-Forwarded-For`,
        rejecting `Tailscale-Funnel-Request`, and rejecting tagged devices
        (which carry no `Tailscale-User-Login` on Serve; tagged automation uses
        Bearer device tokens). Startup fails closed if `identity_auth = true`
        lacks `serve_socket` or has empty `allow_users`.
5.  **Zero secret leaks across CLI, URLs, browser storage, and logs:**
    -   Never pass tokens or auth keys in `argv`, never append `?token=` or
        `?code=` to any generated URL or QR code, and never log pairing URIs or
        fragments.
    -   The unified QR URL places the one-time 128-bit secret strictly in the
        URI fragment (`#code=<22-char-b64url>`), which browsers never transmit
        in HTTP requests or `Referer` headers; `/pair` serves
        `Cache-Control: no-store`, `Referrer-Policy: no-referrer`, strict nonce
        CSP, immediately clears `location.hash` and any query via
        `history.replaceState`, and rejects `?code=` / `?token=` query strings
        with HTTP `400` without echoing, logging, or consuming the value.
    -   Browser/PWA device sessions (`POST /api/auth/pair/web`, shipped,
        requiring a **present** same-origin `Origin`,
        `Content-Type: application/json`, non-`cross-site` `Sec-Fetch-Site`, and
        the 5-attempt burn to block `Origin`-stripped login-CSRF fixation and
        brute force) store an opaque 256-bit token solely in an
        `HttpOnly; Secure; SameSite=Lax; Path=<base_path|/>` cookie
        (`imp_ui_device`, omitting `Secure` only on direct unproxied loopback
        for `imp pair --open`; 30-day TTL; SHA-256 digest in `devices.db`, never
        readable from JS or `localStorage`; authoritative when present in
        `classify_request_auth` with no fallback to static `imp_ui_auth`,
        matching `imp_ui_session`; cleared and revoked by
        `POST /api/auth/logout`). Native companion apps keep tokens in iOS
        Keychain / Android Keystore (`mobile-native.md` §4.2).
    -   Local `imp pair` creates pairings directly against
        `<auth_dir>/devices.db` under its `0600` advisory file lock (requiring
        OS user ownership of `auth_dir` — matching Rex's local-socket-only
        rule), or via owner-authenticated `POST /api/auth/pair/start` from
        Workbench Settings.
    -   `X-Forwarded-For` from trusted `127.0.0.1` preserves each tailnet peer's
        `100.x.y.z` / `fd7a:...` source IP for `pair/exchange` and `pair/web`
        rate limiting (plus the 5-attempt per-code burn).
6.  **Public CT hostname hygiene:** Because Let's Encrypt publishes issued
    `*.ts.net` names to Certificate Transparency logs, `imp up --tailscale`
    notes once on first enable that the hostname (not traffic or endpoints) is
    public in CT and that the service remains unreachable outside the tailnet.
7.  **Instant revocation & clean teardown:**
    -   *Per-device:* `imp pair --revoke <device_id>` (or Workbench *Settings ->
        Remote Access -> Paired Devices -> Revoke*, calling
        `DELETE /api/auth/devices/{device_id}`) immediately invalidates both
        native tokens/`imp_ui_session` and browser `imp_ui_device` cookies and
        terminates active SSE streams within `2 s`
        (`SSE_REVOCATION_POLL_INTERVAL`). Use `--all` to revoke every device.
    -   *Transport:* `imp down --tailscale-off` removes the `tailscale serve`
        mapping immediately (dropping all tailnet ingress while preserving
        `devices.db`, `tailscaled` login, and running agents).
    -   *Tailnet layer:* Removing or expiring a lost phone's key in the
        Tailscale admin console cuts WireGuard connectivity before packets ever
        reach `tailscaled`.

--------------------------------------------------------------------------------

## 4. End-to-End Host Setup & Phone Onboarding Flow

### 4.1 Host Setup Flow (Desktop or Headless Server)

Supported via one-shot install
(`./install.sh --with-service --with-tailscale [--https-port 443] [--pair]`),
post-install CLI (`imp up --tailscale --pair`), or existing running `imp ui`:

1.  **Preflight (read-only, zero side effects):**
    -   Resolve target config (`--config` / `XDG_CONFIG_HOME`), loopback UI port
        (`--port`, else `[ui].port`, else `7700`), `[ui].base_path`, and
        Tailscale HTTPS port (`--https-port`, default `443`). Verify `[ui].bind`
        is loopback (`127.0.0.1` or `::1`); refuse non-loopback binds.
    -   Locate `tailscale` in `PATH` (on macOS, if absent from `PATH`, also
        detect `/Applications/Tailscale.app` and print the exact CLI activation
        hint — never silently download or execute third-party installers).
    -   Run `tailscale status --json` (direct `argv`, 5 s timeout) and check in
        order: daemon reachable -> `BackendState == "Running"` -> Tailnet Lock
        not blocking self -> `Self.DNSName` non-empty ->
        `MagicDNSEnabled == true`.
    -   Run `tailscale serve status --json`: verify `AllowFunnel` is not active
        for `--https-port`, and check whether `--https-port` is already routed
        to another backend. If already routed to the exact same
        `http://127.0.0.1:<port>[<base_path>]` (matching `--set-path` when
        `base_path` is set), treat as idempotent convergence; if routed
        elsewhere, refuse to clobber and suggest `--https-port 8443` (or
        `--force`).
2.  **Fail-closed `[ui]` config convergence (zero-clobber):**
    -   Create `0600` `config.toml` if absent; otherwise patch only missing or
        Tailscale-required `[ui]` fields atomically without overwriting user
        settings or comments: ensure `device_auth = true` (if no `auth_token`
        and not `allow_unauthenticated`), append `"127.0.0.1/32"` and
        `"::1/128"` to `trusted_proxies`, and set `public_url` to
        `https://<dns_name>` (plus `:<https_port>` if non-`443`, plus
        `base_path`). If a supervised `imp ui` is running with stale auth/proxy
        settings, reload or prompt/restart cleanly (`imp up --service`).
3.  **Configure `tailscale serve` (idempotent):**
    -   Execute `tailscale serve --bg --https=<https_port>
        [--set-path=<base_path>] http://127.0.0.1:<port>[<base_path>]` via
        direct `argv` (preserving `base_path` on the target because `--set-path`
        strips its mount prefix, and passing `--set-path=<base_path> off` on
        teardown so sibling handlers on `<https_port>` stay intact).
4.  **Certificate & handshake readiness gate:**
    -   When `imp ui` is listening on `127.0.0.1:<port>`, probe `GET
        https://<dns_name>[:<https_port>][<base_path>]/.well-known/impromptu`
        (bounded backoff up to 30 s, showing
        `Waiting for Tailscale HTTPS certificate…`) and confirm HTTP `200`,
        valid TLS certificate, matching `instance_id`, and `"device"` (or
        `"token"`) in `auth_modes`. Do not render a pairing QR until HTTPS
        responds (with a clear fallback note if `imp ui` is not started yet).
5.  **Print outcome & optional pairing card (`--pair`):**
    -   Print the verified `https://<dns_name>[:<https_port>][<base_path>]` URL,
        one-line teardown command (`imp down --tailscale-off`), and next step
        (`imp pair`). When `--pair` is passed on an interactive TTY, immediately
        mint a 5-minute single-use pairing and render:
        -   1-line phone prerequisite:
            `1. On your phone, install Tailscale and sign in to <tailnet_name>.`
        -   Compact UTF-8 half-block QR code encoding
            `https://<dns_name>[:<https_port>][<base_path>]/pair#code=<secret>`
            (no secret in query string; suppressed when stdout is not a TTY
            unless `--qr` is explicit).
        -   Manual fallback: URL + 8-character code `K7M4-P9Q2` + expiry time
            (`expires in 5m; single use`).

### 4.2 Phone Onboarding Flow

**Prerequisite check (first phone setup):** The phone installs the official
**Tailscale** app (iOS App Store or Google Play), signs in to the same tailnet
(or an ACL-authorized account on that tailnet), and toggles the VPN on. If the
phone is already on the tailnet, onboarding is a single scan:

#### Path A — Mobile Browser & Installable PWA (Zero Companion Install)

1.  **Scan with stock Camera app (or open URL manually):** Scanning the QR opens
    `https://<host>.<tailnet>.ts.net/pair#code=<secret>` in iOS Safari or
    Android Chrome over verified Let's Encrypt TLS (zero certificate warnings,
    full Service Worker and WebAuthn/Web Push secure-context eligibility).
2.  **Fragment scrub & explicit confirmation (`/pair`, shipped):** The
    page immediately strips `#code=` via `history.replaceState`, displays the
    instance `display_name`, exact origin, and an editable device label
    (pre-filled from platform, e.g. `iPhone Safari`, matching Rex's auto-fill),
    plus:
    -   Primary button: **Connect This Browser** -> `POST /api/auth/pair/web`
        with `{ code, device_label, platform }`, consuming the one-time code,
        setting the `HttpOnly; Secure; SameSite=Lax` `imp_ui_device` cookie, and
        redirecting to `<base_path>/`.
    -   Secondary button: **Open in Impromptu App** -> launches
        `impromptu://pair?v=1&url=<enc>&code=<secret>&iid=<instance_id>` without
        consuming the code in the browser.
    -   Manual entry fallback: Navigating directly to
        `https://<host>.<tailnet>.ts.net` (with no `#code=`) renders the sign-in
        card accepting either an 8-character `imp pair` code (`K7M4-P9Q2`,
        case-insensitive, auto-hyphenated) or static `[ui].auth_token` (when
        configured).
3.  **PWA installation & iOS cookie-jar handoff:**
    -   *Android Chrome:* Tapping *Install app* (or the browser install banner)
        installs the standalone PWA sharing Chrome's origin cookie store — stays
        signed in immediately.
    -   *iOS Safari:* Tapping *Share -> Add to Home Screen* installs the
        standalone PWA (`manifest.webmanifest`, `apple-touch-icon.png`,
        `sw.js`). Because iOS isolates standalone Home Screen storage from
        Safari, first launch from the Home Screen opens the sign-in card with a
        one-line hint (*"Run `imp pair` and enter the 8-character code"* — no
        camera dance required) and mints a dedicated revocable `device_id` (e.g.
        `iPhone Home Screen`). Users intending to install the iOS PWA can also
        tap *Add to Home Screen* directly from `/pair` before consuming the
        8-character code.

#### Path B — Native iOS & Android Companion App (`clients/mobile/`)

1.  **Entry:** Either tap **Open in Impromptu App** from `/pair`, scan the QR
    inside Zone A's *Add Server -> Scan QR* (which accepts both
    `impromptu://pair?v=1&...` and `https://.../pair#code=...`), paste either
    link, or enter `<host>.<tailnet>.ts.net` (auto-normalized to `https://`)
    plus the 8-character `imp pair` code (pasting a link never triggers camera
    permission).
2.  **Discovery & inline Tailscale check:** Zone A probes
    `GET /.well-known/impromptu` (fallback `GET /api/hello`). If a
    `tailscale_dns` or `tailscale_cgnat` host is unreachable (non-TLS failure),
    Zone A preserves the unconsumed pairing code strictly in memory (for its
    remaining 300 s TTL, never persisted or sent to `pair/exchange`) and shows a
    focused card prompting the user to make sure Tailscale is installed, signed
    in to the same tailnet, and connected, with **Retry** and **Cancel** (wiping
    the code immediately on cancel, host/code edit, or TTL expiry).
3.  **Origin confirmation & Keychain/Keystore exchange:** Once discovery
    succeeds, Zone A shows the mandatory origin-confirmation sheet (scheme,
    host, port, `base_path`, verified TLS badge, `display_name`, `instance_id`),
    exchanges the code via `POST /api/auth/pair/exchange`, stores access +
    rotating refresh tokens in Keychain/Keystore, obtains a 15-minute
    `HttpOnly; Secure; SameSite=Lax` `imp_ui_session` cookie via
    `POST /api/auth/session` inside that `pairing_id`'s isolated Zone B
    `InstanceView`, and opens the live Workbench (`mobile-native.md` §2.4,
    §4.2).

### 4.3 Offline, Sleep & Roaming Reconnect

-   **Wi-Fi <-> cellular & IPv6-only cellular:** Tailscale maintains the
    underlying WireGuard tunnel across interface changes (using direct UDP when
    NAT traversal succeeds and DERP over TCP 443 on strict firewalls or
    IPv6-only carriers) while keeping the `https://<host>.<tailnet>.ts.net`
    origin constant.
-   **SSE & background resume:** When iOS/Android suspends the app or a path
    switch drops the TCP stream, `ImpClient` reconnects `GET /api/events` with
    `Last-Event-ID` and jittered backoff; on short resumes, suppress transient
    error flashes during the initial reconnect attempt and replay missed deltas
    seamlessly (falling back to a snapshot read only on `sse_max_gap` overrun).
-   **Offline reads, queued writes & zero false sign-outs:** When the phone is
    offline, Tailscale is toggled off (including when a second VPN takes the OS
    VPN slot), or the host laptop is asleep, `StoreTransport`
    ([`offline.md`](./offline.md)) serves cached views, shows a calm `Offline`
    indicator, queues idempotent writes with `client_op_id`, and drains them on
    reconnect. Network or DNS failures never clear `imp_ui_device` cookies or
    Keychain refresh tokens; only a confirmed online `401` marks the pairing as
    requiring re-auth.
-   **Push notifications over Tailscale:** Because APNs and FCM push servers
    cannot reach a private tailnet directly, the host initiates **outbound**
    HTTPS to the stateless HPKE push relay (`mobile-native.md` §5; default
    `e2ee` mode delivers decrypted notification content even when the phone is
    temporarily off-tailnet, while `wake` mode shows a generic local alert if
    Tailscale is disconnected) and directly to browser Web Push endpoints for
    VAPID PWA notifications.

--------------------------------------------------------------------------------

## 5. Failure-Mode & Edge-Case Matrix

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Failure / Edge Case | Detection | Fail-Closed Behavior & Exact User Remediation |
|---|---|---|
| `tailscale` CLI missing | `PATH` lookup (plus `/Applications/Tailscale.app` check on macOS) | Exit non-zero; print OS install URL/command (and macOS Tailscale CLI setting) + re-run command; never auto-download third-party binaries. |
| `tailscaled` stopped or unreachable | `tailscale status --json` non-zero / socket error | Exit non-zero; print `Open Tailscale.app` (macOS) or `systemctl status` / start remediation for the `tailscaled` service (Linux). |
| Logged out or expired node key | `BackendState` in `NeedsLogin`, `NoState`, `Stopped`, or `Self.KeyExpiry` in past | Exit non-zero; print `tailscale up` (macOS) / `sudo tailscale up` (Linux) (and `AuthURL` if reported in status JSON). |
| Pending admin machine approval | `BackendState == "NeedsMachineAuth"` | Exit non-zero; print `Approve this machine at https://login.tailscale.com/admin/machines` and re-run. |
| Tailnet Lock blocking host node | `tailscale status --json` / `tailscale lock status` reports unsigned self key | Exit non-zero; print the node key and `tailscale lock sign <nodekey>` command to run on a signing device. |
| MagicDNS disabled or empty `Self.DNSName` | `CurrentTailnet.MagicDNSEnabled == false` or missing `Self.DNSName` | Exit non-zero; point to `https://login.tailscale.com/admin/dns` (*DNS -> MagicDNS*) and re-run. |
| HTTPS certs or Serve disabled on tailnet | Empty `CertDomains` or `tailscale serve` stderr indicates HTTPS/Serve disabled | Exit non-zero; point to `https://login.tailscale.com/admin/dns` (*DNS -> HTTPS Certificates*) and surface any Tailscale enablement URL verbatim. |
| Linux non-root Serve permission denied | `tailscale serve` stderr `Access denied` / operator check | Exit non-zero; print `sudo tailscale set --operator="$USER"` and re-run (no root daemon for `imp ui`). |
| Initial Let's Encrypt cert pending / slow | HTTPS probe to `/.well-known/impromptu` pending after `tailscale serve` | Show `Waiting for Tailscale HTTPS certificate…` with bounded 30 s retry; withhold QR until TLS succeeds; on timeout print `tailscale cert <dns_name>` diagnostic + retry command. |
| Tailscale Serve `:443` already mapped elsewhere | `tailscale serve status --json` shows different upstream on target port/path | Refuse to overwrite existing service; print current target and offer `imp up --tailscale --https-port 8443` (or `[ui].base_path` subpath mount). |
| Local UI port `:7700` conflict or `imp ui` down | TCP connect + `GET http://127.0.0.1:<port>/.well-known/impromptu` (`service == "impromptu"`) | If foreign service holds `<port>`, abort before configuring Serve (never expose a non-Impromptu local port!) and suggest `--port <free>`. If nothing listens, configure Serve and suggest `imp up --service` / `imp ui`. |
| Linux SSH logout kills daemon / macOS sleep | `imp up --service` / `imp status` checks `loginctl show-user` `Linger` on Linux | Suggest `loginctl enable-linger "$USER"` on Linux; note macOS sleep pauses connections until wake (sessions and SQLite Store persist). |
| Tailscale Funnel accidentally enabled | `AllowFunnel` true in `tailscale serve status --json`, or `Tailscale-Funnel-Request` header at runtime | CLI flags error with `tailscale funnel --https=<port> off`; `clients/web/src/auth.rs` rejects every Funnel request with `403 Forbidden` while `[ui].allow_funnel = false`. |
| Host MagicDNS rename / tailnet change | `[ui].public_url` differs from `Self.DNSName` on re-run or `imp status` | Update `[ui].public_url` on `imp up --tailscale`; `imp status` reports drift; phones pair the new origin explicitly (Zone A never silently follows cross-origin redirects). |
| Self-hosted control server (Headscale) | Non-`*.ts.net` `Self.DNSName` in `tailscale status --json` | Accept any valid DNS name returned by `Self.DNSName` (no hardcoded `.ts.net` requirement); verify HTTPS probe and explain custom CA / ACME requirements if TLS fails. |
| Corporate/managed device policy, split-VPN, or low MTU | Host/phone MDM blocks Tailscale, second VPN conflicts on routing/DNS, or tunnel MTU `< 1280` stalls large SSE responses | Stay strictly opt-in (never alter OS firewall, routing, or MDM state); advise checking organization VPN/tunnel policy before installing or enabling Tailscale; keep SSE heartbeat + response compression active across constrained/DERP paths, and point non-Tailscale hosts to standard HTTPS reverse-proxy options (`mobile-native.md` §4.3). |
| Phone off-tailnet, wrong account, ACL deny, or second VPN | `*.ts.net` DNS/connect failure; Zone A `hostKind` is `tailscale_dns` or `tailscale_cgnat` | Keep unconsumed pairing code in memory; show Tailscale install / toggle / same-account / ACL / single-VPN-slot checklist + **Retry**; never wipe existing paired sessions. |
| Bare `100.64.0.0/10`, `fd7a:115c:a1e0::/48`, or `http://*.ts.net` entered | `clients/mobile/src/discovery.ts` `classifyHost` (`*.ts.net`, `*.beta.tailscale.net`, CGNAT, Tailscale ULA) | Reject cleartext HTTP (ATS/NSC clean) and show `imp up --tailscale` + `imp pair` guidance. |
| Expired, used, 5-attempt-burned, or wrong QR code | `pair/exchange` or `pair/web` typed error; Zone A URI validator detects non-pairing URLs | Surface specific reason (expired vs. used vs. rate-limited vs. non-pairing download QR) and prompt `imp pair` for a fresh code. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 6. CLI, Config & UI Surface

All Tailscale and service flows live under the unified `imp up`, `imp down`,
`imp status`, and `imp pair` CLI surface (plus `install.sh`, which accepts
`--tailscale` / `--with-tailscale` and `--no-tailscale`):

```sh
# 1. Core install + optional service + Tailscale HTTPS + interactive pairing
./install.sh --with-service --tailscale [--https-port 443] [--pair]

# 2. User service install/start, read-only status & uninstall (preserves data)
imp up --service [--port 7700] [--dry-run] [--json]
imp status [--check] [--json]
imp down --uninstall-service [--dry-run] [--json]

# 3. Idempotent Tailscale HTTPS setup, pairing, status & teardown (M0 + M1)
imp up --tailscale [--port 7700] [--https-port 443] [--pair] \
  [--dry-run] [--json]
imp status [--json]                     # running processes, URLs & health
imp down --tailscale-off [--dry-run] [--json]   # remove Serve mapping only

# 4. Device pairing & revocation (terminal QR rendered by default in text mode)
imp pair [--read-only] [--ttl 300] [--label NAME] [--url URL] \
  [--native-qr] [--no-qr] [--no-wait] [--open] [--json]
imp pair --list [--json]
imp pair --revoke <DEVICE_ID> [--json]
imp pair --revoke-all [--json]
```

**Configuration contract (`~/.config/impromptu/config.toml`, mode `0600`):**

```toml
[ui]
bind = "127.0.0.1"
port = 7700
device_auth = true                              # shipped; default on loopback
public_url = "https://studio.tail1234.ts.net"   # shipped; set from Self.DNSName
trusted_proxies = ["127.0.0.1/32", "::1/128"]   # shipped; set by M1 setup
allow_funnel = false                            # shipped; fail-closed default
funnel_allow_paths = []                         # shipped; scoped paths only

# Optional M3 passwordless Tailscale identity auth (Unix socket only; off by default):
# [ui.tailscale]
# identity_auth = false                         # [planned: M3]
# serve_socket = ""                             # [planned: M3] unix socket for tailscale serve
# allow_users = ["alice@example.com"]           # [planned: M3] tailscaled-verified logins
# read_only_users = []                          # [planned: M3]
```

**Read-only status endpoint (`GET /api/auth/remote-access`, shipped):**

-   Restricted to direct-human, non-tainted `owner` callers (`401` when
    unauthenticated on auth-enabled servers; `403` for `read_only`, agent,
    non-direct, tainted, or non-admin callers) with
    `Cache-Control: private, no-store` and `Vary: Cookie, Authorization`.
-   Runs `tailscale status --json` and `tailscale serve status --json` under a
    shared `<= 2 s` PGID timeout with scrubbed child environment and zero host
    mutation (overridable via `ServerConfig::with_tailscale_bin` for hermetic
    tests), returning `state` (`off | not_installed | daemon_stopped |
    needs_login | needs_machine_auth | cert_pending | active | funnel_warning`),
    `https_url`, `public_url`, `dns_name`, `tailnet_name`, `device_auth`,
    `trusted_proxies_configured`, `allow_funnel`, `funnel_allow_paths`,
    `funnel_active`, and CLI remediation `hints` (never `auth_token`, `AuthURL`,
    or pairing secrets).

**Workbench UI surface (`Settings -> Remote Access`, shipped in M2):**

-   Unified single-section disclosure in
    `packages/workbench/ui/settings.{ts,css}` (preserving `#paired-devices` /
    `PAIRED_DEVICES_SECTION_ID` deep-links and `cat:paired-devices` selectors,
    lazy chunk only) hydrating `GET /api/auth/remote-access` (secret-free SWR,
    `preserveDom`, sign-out/`401` wipe, offline-safe, graceful omission on
    `403`/`404`). Displays the Tailscale Serve status badge (`Off`,
    `Needs sign-in`, `Certificate pending`, `Active`, or `Funnel warning`),
    copyable `https://<host>.<tailnet>.ts.net` URL, copyable non-mutating CLI
    command (`imp up --tailscale` / `imp down --tailscale-off`), prominent
    `funnel_warning` and
    `cert_pending` callouts, **Connect Phone** `<imp-dialog>` (defaulting the
    ISO/IEC 18004 QR to `offer.web_pair_url` `/pair#code=...` with an optional
    native `impromptu://` switch, `cert_pending` QR gate, 8-char code + Copy,
    scope picker, live countdown, and auto-transition to `Device paired`), and
    compact **Paired Devices** rows (`<= 40 px` desktop / `<= 56 px` mobile,
    label, browser/PWA & native platform, scope badge, optional advisory
    `tailscale_login`, relative last-seen with em-dash fallback, and
    `<imp-confirm-gate>`-guarded **Revoke** with `0 ms` optimistic toast morph,
    rollback on error, and `E_OFFLINE_ONE_WAY` offline disablement). Changing
    transport settings remains a local CLI action (`imp up --tailscale` /
    `imp down --tailscale-off`) so a remote browser session cannot mutate host
    `tailscaled`.

--------------------------------------------------------------------------------

## 7. Verification Plan & Phased Milestones

### 7.1 Deterministic Verification (Hermetic — Never Touches Host `tailscaled`)

1.  **CLI unit & integration tests (`imp/tests/`):** Temp `HOME`/`XDG_*` and
    stubbed `tailscale` executables on `PATH` covering every §5 host state:
    missing binary, daemon stopped, `NeedsLogin`, `NeedsMachineAuth`, Tailnet
    Lock unsigned, MagicDNS off, HTTPS certs off, operator permission denied,
    foreign service on `:7700` (refused), existing `:443` Serve conflict
    (refused without `--force`; clean with `--https-port 8443`), `AllowFunnel`
    detected (refused), zero-clobber `[ui]` convergence, idempotent re-run,
    certificate-pending -> available gate, `--status`, `--off`, `--dry-run`,
    `--json`, and zero secrets in `argv` or stdout logs.
2.  **HTTP/auth security tests (`clients/web/`):**
    -   `Tailscale-Funnel-Request` rejected with `403` across all routes (both
        trusted and untrusted peers, including `/.well-known/impromptu` and
        `/api/auth/pair/*`) when `allow_funnel = false`, and restricted strictly
        to `funnel_allow_paths` when `allow_funnel = true`.
    -   `Tailscale-User-*` and `Tailscale-Headers-Info` stripped from untrusted
        peers, rejected on control characters, never accepted as authentication
        on TCP `127.0.0.1`, and in M3 accepted solely on `serve_socket` from the
        verified `tailscaled` UID for listed `allow_users` (tagged callers
        denied).
    -   `/pair` fragment handling: strict CSP, `Cache-Control: no-store`,
        `Referrer-Policy: no-referrer`, immediate `history.replaceState` hash
        scrub, non-consumption on *Open in Impromptu App*, single-use
        consumption on `POST /api/auth/pair/web`,
        `HttpOnly; Secure; SameSite=Lax` cookie attributes behind trusted
        `X-Forwarded-Proto: https`, CSRF enforcement on
        `https://<host>.<tailnet>.ts.net`, per-peer `X-Forwarded-For` rate
        limiting, and `<= 2 s` SSE disconnect on revoke.
3.  **Mobile companion tests (`clients/mobile/tests/`):** `classifyHost` coverage for
    `*.ts.net`, `*.beta.tailscale.net`, `100.64.0.0/10`, and
    `fd7a:115c:a1e0::/48`; scanner acceptance of both `impromptu://pair?v=1&...`
    and `https://.../pair#code=...` with mandatory origin confirmation;
    unreachable-Tailscale retry card preserving the unconsumed code; and
    offline/roaming SSE `Last-Event-ID` resume without false credential wipe.
4.  **Manual end-to-end smoke (macOS + Linux host, iPhone + Android phone):**
    Fresh `./install.sh --with-service --with-tailscale` -> `imp pair` -> scan
    from stock Camera into Safari/Chrome -> install PWA (including iOS Home
    Screen 8-char code step) and pair native companion -> toggle Wi-Fi to
    cellular and airplane mode -> queue offline message -> reconnect and confirm
    single causal commit -> revoke device and confirm immediate sign-out ->
    `imp down --tailscale-off`.

### 7.2 Phased Milestones (`0 LOC` in `core/` Across Every Phase)

-   **M0 — Opt-in host bootstrap (shipped):** `install.sh --tailscale`
    (alias `--with-tailscale`, with `--https-port` and `--pair`) and
    `imp up [--setup|--service|--tailscale]` / `imp down
    [--uninstall-service|--tailscale-off]` / `imp status` (with `--port`,
    `--dry-run`, `--json`).
-   **M1 — Fail-closed auth, Funnel guard, `imp pair` & PWA phone flow
    (shipped):**
    *Backend/PWA slice:* runtime `Tailscale-Funnel-Request` `403` guard,
    `[ui].{allow_funnel, funnel_allow_paths}`, `Tailscale-User-*` stripping, and
    advisory `tailscale_login` metadata in `clients/web/src/auth.rs` and
    `clients/web/src/tailscale.rs`; `web_pair_url`, `/pair#code=...` landing page,
    `POST /api/auth/pair/web` `imp_ui_device` cookie, and 8-char code tab on the
    sign-in card; read-only `GET /api/auth/remote-access`, `encode_qr` /
    `render_qr_terminal`, and offline `DeviceAuthStore` helpers. *CLI slice:*
    `imp pair` (`--list`, `--revoke`, `--revoke-all`) with terminal QR by
    default (`--qr`, `--no-qr`, `--native-qr`, `--open`, `--json`) via
    `UiBackend`; and `imp up --tailscale` convergence
    for `[ui].{device_auth, trusted_proxies, public_url}`, loopback-bind and
    foreign-port checks, `:443` conflict checks, Funnel audit, `--set-path`
    subpath preservation, cert-readiness gate, `--https-port`, and `--pair`
    (with `imp status` and `imp down --tailscale-off`).
-   **M2 — Workbench Remote Access panel & native companion polish (shipped):**
    *Settings -> Remote Access* section in
    `packages/workbench/ui/settings.{ts,css}` (read-only status badge, copyable
    HTTPS URL and non-mutating CLI command, Funnel/`cert_pending` callouts,
    unified `/pair#code=` one-click *Pairing Mode* QR dialog with optional
    native
    `impromptu://` switch and `cert_pending` gate, and compact *Paired Devices*
    rows with advisory `tailscale_login`, relative last-seen, and
    `<imp-confirm-gate>` revoke); mobile companion slice:
    `clients/mobile/src/discovery.ts` (and `ServerURL.swift`) Tailscale ULA and
    `*.beta.tailscale.net` classification, dual-format QR parsing, and inline
    Tailscale-unreachable retry card holding unconsumed codes.
-   **M3 — Optional Unix-socket Tailscale identity auth (multi-user teams):**
    `[ui.tailscale]` `serve_socket` + `SO_PEERCRED`/`LOCAL_PEERCRED`
    `tailscaled` UID verification + `allow_users`/`read_only_users` principal
    mapping, plus `imp up --tailscale --unix-socket` `[planned]` for zero-code
    team access
    on shared tailnets without shared-loopback header-spoofing risk.

--------------------------------------------------------------------------------

## 8. Open Decisions for Owner

1.  **Local desktop ergonomics when `device_auth = true` is auto-enabled (M1):**
    Require a one-time `imp pair --open` browser cookie on `http://127.0.0.1`
    too (*recommended* — simplest uniform rule and blocks other local
    processes), or move `tailscale serve` directly onto a dedicated Unix socket
    in M1 so `127.0.0.1` stays local-only while the Serve socket enforces
    `device_auth`?
2.  **M3 Tailscale identity mode demand:** Keep M3 scoped to `tailscale serve`
    over Unix socket + `allow_users` (*recommended* — zero external daemon or Go
    code), or defer M3 entirely until multi-user team tailnets need zero-code
    sign-in on top of `imp pair`?
3.  **Optional out-of-process `tsnet` helper plugin (future):** Confirm keeping
    embedded
    `tsnet` out of scope for M0–M3 (relying on the host and mobile Tailscale
    apps), reserving a separate downloadable out-of-process helper only if users
    report
    environments where installing `tailscaled` is blocked (e.g. rootless
    containers without TUN).

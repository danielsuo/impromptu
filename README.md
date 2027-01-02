# Impromptu

Powerful primitives, effortless composition.

Impromptu is a minimal runtime where actors coordinate through scoped state,
protocols, and permissions:

-   **Actors** — humans and agents acting with explicit identity and
    capabilities.
-   **Scoped State** — externalized, domain-free state over nodes, edges, and
    events, bounded by scopes.
-   **Protocols** — self-contained packages defining which events an actor
    subscribes to and how it responds within a scope.
-   **Scoped Permissions** — explicit, auditable grants governing **what** an
    actor may access (protocols, tools, resources), **when** it applies (once,
    always, or time-bounded), and **where** it holds (a scope or set of scopes).

## Getting started

**Release (default)** — downloads the latest SHA-256-verified prebuilt binary
and configures `install.toml` to track GitHub Releases:

```sh
curl -fsSL https://suo.is/imp | sh
```

**HEAD (from source)** — keeps a persistent `git` clone of `main` in
`~/.local/share/impromptu/src` (override with `--src-dir`), installs missing OS
build dependencies and Rust `>= 1.93` via `rustup`, builds from source, and
tracks `origin/main` for updates:

```sh
curl -fsSL https://suo.is/imp | sh -s -- --head
```

Re-running either command is safe and idempotent: it preserves `config.toml` and
`store.db`, and lets you switch between `--release` and `--head`. If Tailscale
is already running, the installer automatically configures private HTTPS via
`imp up --tailscale` (use `--no-tailscale` for localhost-only, or `--tailscale`
to install or sign in); run `imp pair` anytime for a mobile pairing QR code.
On mobile, iOS pairs with the native companion app or browser PWA, and Android
is served by the canonical installable PWA (100% Web/PWA feature parity, zero
WebView skew; a TWA Play Store wrapper is an optional future path).

## CLI commands

### Lifecycle

-   `imp up` — (re)start the full Impromptu stack (`state`, `ui`, `agent`, and
    `lead`; auto-configures on first run). Supports `--detach`, `--service`,
    `--tailscale`, and `--pair`.
-   `imp down` — stop Impromptu cleanly while preserving all data.
-   `imp status` — show running processes, URLs, version, commit link, and health.
-   `imp upgrade` — update Impromptu and reload cleanly if running.
-   `imp version` — show detailed version, commit link, and build info
    (`--short`, `--commit`, `--commit-url`, `--json`, `--agent`).

### Services

For split-host, standalone, or cloud deployments (each also accepts `--service`
to run as an OS user background service):

-   `imp state` — run the State server, or manage data (`seed`, `backup`,
    `migrate`, `mirror`, `scope`).
-   `imp ui` — run the web UI server (embedded `--state <PATH>` or remote
    `--endpoint <ID=URL>`).
-   `imp agent` — run an outbound-only agent peer against State servers.

### Configure

-   `imp pair` — pair a phone or browser (prints a scannable terminal QR code by
    default) and manage paired devices (`--list`, `--revoke <ID>`,
    `--revoke-all`).
-   `imp secret` — store, list, or delete API keys and secrets (`set`, `list`,
    `delete`; reads values from a hidden prompt or `--stdin`).
-   `imp pkg` — install, remove, and manage packages (including `install`,
    `uninstall`, `list`, `enable`, `disable`, and `setup`).

### Optional pages

Views, Diff, Computer, and Chief of Staff ship with Impromptu but are off by
default. Turn a page on or off, then restart:

```sh
imp pkg enable views    # or: diff, computer, cos
imp pkg disable views
imp up --detach
```

Diff shows uncommitted work in one Git repository. Name it in your config file:

```toml
[plugins.diff]
enabled = true
repo_root = "/path/to/your/repo"
```

### Examples

```sh
# Start (or restart) in the background
imp up --detach

# Or run as an OS user service with Tailscale HTTPS and print a pairing QR code
imp up --service --tailscale --pair

# Check health, run readiness checks, update, or stop (preserves data)
imp status
imp status --check
imp upgrade
imp down

# Pair a device, store an API key (hidden prompt), and list installed packages
imp pair
imp pair --list
imp secret set ANTHROPIC_API_KEY
imp pkg list
```

Global options: `--config <PATH>`, `--json`, `--agent`, and `-v`/`--verbose`.
Run `imp <command> --help` for all flags and subcommands.

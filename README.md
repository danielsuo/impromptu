# Impromptu

Powerful primitives, effortless composition.

Impromptu is a minimal runtime where actors coordinate through scoped state and
protocols:

-   **Actors** — humans and agents acting with explicit identity and
    capabilities.
-   **Scoped State** — externalized, domain-free state over nodes, edges, and
    events, bounded by scopes.
-   **Protocols** — self-contained packages defining which events an actor
    subscribes to and how it responds within a scope.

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
`imp setup tailscale` (use `--no-tailscale` for localhost-only, or `--tailscale`
to install or sign in); run `imp pair` anytime for a mobile pairing QR code.

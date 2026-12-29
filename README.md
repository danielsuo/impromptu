# Impromptu

Powerful primitives, effortless composition.

Impromptu is a minimal runtime where actors coordinate through scoped state and
protocols:

-   **Actors** — humans (via the UI, the human API) and agents (priority event
    queues) acting with explicit identity and capabilities.
-   **Scoped State** — externalized, domain-free state in the Store
    (`packages/store/`) bounded by Scopes over nodes, edges, and events.
    Projects, channels and rooms, 1:1 DMs, private agent homes, shared read-only
    knowledge, and disposable scratch turns are all Scopes, with no extra
    container types.
-   **Protocols** — self-contained packages under `packages/` (such as `shell`,
    `swarm`, `tasks`, `knowledge`, `flywheel`, and opt-in `github`) defining
    which events an actor subscribes to and how it responds inside a scoped
    Store handle.

```sh
curl -fsSL https://suo.is/imp | sh
```

## Scoped State

The Store stays domain-free and enforces one minimal Scope primitive:

-   **`scope_id`** — envelope on every node, edge, and event (defaulting to
    `default`).
-   **`ScopeToken`** — unforgeable HMAC-signed token granting `read` and `write`
    scopes, with strictly attenuated child tokens for sub-agents and turns.
-   **`epoch`** — per-Scope monotonic counter; bumping it immediately revokes
    live tokens.
-   **`policy:*`** — owner-protected nodes inside a Scope (owner-only write,
    readable in scope).

The Store protects `policy:*` nodes without encoding domain rules. Each package
stores its own policy slice (`policy:scope:<scope_id>:<pkg>`) inside a Scope and
enforces it at its own actuator boundary, fail-closed and intersected with the
host ceiling.

## License

[MIT](LICENSE)

---
title: Scoped State
status: active
summary: Minimal domain-free Store Scope primitive, ScopeToken HTTP/SSE transport, and per-package policy contract.
updated: 2026-12-30
---

# Scoped State

Impromptu coordinates around three top-level concepts: **Actors**, **Scoped
State**, and **Protocols**. Policies are owner-protected metadata stored inside
a Scope rather than a fourth pillar, and Scoped State lives strictly above
`core/` inside `state/store/` and `state/http/` with zero `core/`
changes.

## 1. Ontology: Actors · Scoped State · Protocols

-   **Actors** — humans (via the UI and authenticated clients) and agents
    (priority event queues) acting with explicit canonical identity
    (`human:<id>` or `agent:<id>`) and bounded capabilities.
-   **Scoped State** — externalized, domain-free state in the Store
    (`state/store/`) partitioned by Scopes over nodes, edges, events, and
    typed ORM tables. Projects, channels and rooms, 1:1 DMs, private agent
    homes, shared read-only knowledge, and disposable scratch turns are all
    Scopes, with no extra container types.
-   **Protocols** — self-contained packages under `packages/` (such as `shell`,
    `swarm`, `tasks`, `knowledge`, `flywheel`, and opt-in `github` or `cos`)
    that subscribe to events and act through a scoped Store handle with disjoint
    write ownership and deny-wins composition.

## 2. Minimal Four-Piece Store Primitive (`state/store/`)

The Store remains completely domain-free and owns only four primitives:

1.  **`scope_id` envelope (default `default`)** — Scoped writes stamp a
    `scope_id:<id>` tag on nodes without mutating node bodies or strict schemas,
    stamp `scope_id` on scoped node, edge, emitted, and table event payloads,
    and derive edge scope from the source node. Unscoped callers keep existing
    behavior with no added tags or payload fields. Scope IDs are `1..=112`
    bytes of `/`-delimited lowercase `[a-z0-9._-]` segments (up to 16 segments,
    no `.`/`..`, no leading/trailing `-`, and no `:`) so
    `policy:scope:<scope_id>` and `policy:scope:<scope_id>:<pkg>` remain
    unambiguous.
2.  **HMAC-signed `ScopeToken` (`st1.<b64url>.<hex_mac>`)** — Unforgeable
    HMAC-SHA256 capability token (domain `scope-token-v1:`) verified in constant
    time before decoding. Binds `store_uid`, `token_id`, `actor`,
    `read_scopes`, `write_scopes`, per-scope `epochs`, and `expires_at_ms`.
    Child attenuation enforces `child.read_scopes` as a subset of the parent,
    each `child.write_scopes` entry equal to a parent write scope or a strict
    `/`-delimited descendant (inheriting ancestor epochs),
    `now_ms < child.expires_at_ms <= parent.expires_at_ms`, a distinct
    `token_id`, and no escalation to another `human:*` principal.
3.  **Per-Scope monotonic `epoch`** — Non-deletable `ScopeDescriptor` nodes at
    `policy:scope:<scope_id>` hold only `{ scope_id, epoch, owner }`, starting
    at `epoch = 1` with a canonical `human:<id>` owner. Scope-bound handles
    require exact epoch matches (pinned with version preconditions on commit).
    Bumping `epoch` immediately invalidates every prior-epoch token across
    reads, queries, commits, dedupe lookups, re-binding, and already-open
    subscriptions (including strict `/`-child tokens via inherited ancestor
    epochs).
4.  **Owner-protected `policy:*` nodes** — Only a Scope's verified,
    non-revoked human owner (or the internal `store` principal) may create,
    modify, tag, or delete `policy:scope:*` or scoped `policy:*` nodes. Any
    actor whose `ScopeToken` grants read access on the Scope may read them.

Scope-bound handles (`Store::with_signed_scope_token`) hide out-of-scope nodes,
edges, events, tags, and table rows (pushing down `scope_id` predicates before
query limits and returning uniform denials or `None` on out-of-scope targets),
verify actor, liveness, and in-scope contents before replaying deduplicated
commits, and reject global export, sibling, scratch, file-action, prune, and
drop-table operations, as well as mutations to global control-plane nodes
(`store:*`, `system:maintenance`, `system:host_seal_key`, and the canonical
declarative `policy:*` bundle nodes) and `store_members` writes or
`ensure_table` DDL (including on `default`-scoped handles, returning a uniform
denial before checking preconditions or forwarding to a remote RPC backend).

## 3. Per-Package Policy Contract (`policy:scope:<scope_id>:<pkg>`)

The Store and HTTP transport never encode or parse domain lifecycle states,
budgets, or tool rules. Instead, each package owns an opaque JSON policy slice
at `policy:scope:<scope_id>:<pkg>` (for example,
`policy:scope:proj-a:github` or `policy:scope:proj-a:shell`):

-   **Owner-only write:** Only the Scope's human `owner` may write or delete
    `policy:scope:<scope_id>:<pkg>`. A scoped agent holding both `read` and
    `write` on `<scope_id>` can read the node and is denied (`403`) on any
    mutation or deletion.
-   **Actuator-boundary enforcement:** Each package (and the Runner for local
    compute boundaries such as workspace directory, vault partition, and host
    capability ceiling) reads its own slice and enforces it at its own actuator
    boundary.
-   **Fail-closed intersection:** Effective authority is always the strict
    intersection of the Scope's package policy slice and the host ceiling;
    missing, unreadable, or invalid policy inputs fail closed, and multiple
    attached policies compose deny-wins.

## 4. HTTP/SSE Transport & Control Plane (`state/http/`)

Servers advertise `store.scoped_state_v1` in `/api/hello` and configure the
32-byte signing key via `StoreHttpServerBuilder::scope_token_secret` (defaulting
to `StoreServerAuth::secret()` when armed, else a fresh ephemeral secret;
zeroized and never exposed via any getter or HTTP response).

### Token Transport & Binding

-   **Headers:** Present a signed `st1.*` token via
    `Authorization: Bearer st1....` or `X-Impromptu-Scope-Token: st1....`
    (standalone, or paired with a primary credential whose principal must match
    `token.actor()`). Requests without a `ScopeToken` keep existing auth and
    behavior unchanged.
-   **Fail-closed parsing:** Duplicate, empty, malformed, non-`st1.`,
    forged, expired, cross-`store_uid` (since `store_uid` is bound into the
    HMAC input before decoding), or query-string (`?scope_token=`) tokens return
    `401`. Conflicting `st1.*` values across both headers, actor mismatches,
    and post-MAC `store_uid` or pinned-credential mismatches return `403`.
-   **Authority clamping & allowlist:** Scope-bound requests bind via
    `Store::with_signed_scope_token`, clamp `AuthScope` to at most `Peer` (or
    `ReadOnly` when `write_scopes` is empty or the primary credential is
    `ReadOnly`), fold a non-secret token digest into weak `ETag` viewer tags
    (with `HeadFallback` revision sources, table-level `table_revs` still folded
    on table reads to match `POST /api/v1/table_revs`, and
    `Vary: ..., x-impromptu-scope-token`),
    and permit only `GET /api/auth/status`, `POST /api/v1/read`,
    `POST /api/v1/query`, `POST /api/v1/commit`, `POST /api/v1/table_revs`,
    `POST /api/v1/tables/ensure`, `POST /api/v1/leases/{acquire,renew,release}`,
    `GET /api/v1/ops/{client_op_id}?expected_request_hash=...`,
    `GET /api/v1/events`, and `POST /api/v1/scope-tokens/attenuate`. All other
    authenticated routes (unscoped token/session/invite/pairing minting,
    `auth/exchange`, admin/audit export, event pruning, `scratch`, blobs, raw
    `op_status`/op mutations, push, relay, and traces) return `403`. Note that a
    self-minted `human:*` `ScopeToken` retains the Store's in-scope owner write
    rights on `policy:scope:*` and scoped non-declarative `policy:*` nodes via
    `POST /api/v1/commit` even though owner control-plane routes return `403`,
    while every `ScopeToken` (including `Owner`, `agent:lead`, and
    `default`-scoped tokens) is denied (`403`) on `store:*`,
    `system:maintenance`, `system:host_seal_key`, canonical declarative
    `policy:*` nodes, and `store_members` writes or `POST /api/v1/tables/ensure`
    (mixed batches fail atomically with zero DDL).
-   **Live SSE teardown:** `GET /api/v1/events` filters batches through the
    bound `Store` (dropping out-of-scope events without cross-scope `resync`
    noise), wakes immediately on `policy:scope:<scope_id>` descriptor changes,
    and schedules a clamped expiry timer against `expires_at_ms`. On epoch bump
    or expiry, the stream closes cleanly without delivering post-bump events;
    subsequent calls return `403` (`E_EPOCH_REVOKED`) or `401`
    (`E_UNAUTHORIZED`).
-   **Redaction:** `st1.*` token payloads are scrubbed to `st1.[REDACTED]` in
    HTTP error responses, client errors, and token-bearing `Debug` outputs.

### Control-Plane Endpoints

Hierarchical `/`-delimited `scope_id` path segments are percent-encoded (for
example, `proj-a%2Fsub`). Token routes live under `/api/v1/scope-tokens` so
they never collide with a Scope named `tokens`. All request bodies reject
unknown fields (including caller-supplied `epochs`).

-   `POST /api/v1/scopes` — unscoped active human owner; creates a
    `ScopeDescriptor` at `epoch = 1` (`{ scope_id, owner? }`, `201 Created`,
    `409` if already present).
-   `GET /api/v1/scopes/{scope_id}` — unscoped active human owner matching
    `desc.owner`; reads the `ScopeDescriptor` (`404` if absent).
-   `POST /api/v1/scopes/{scope_id}/epoch` — unscoped active human owner
    matching `desc.owner`; atomically increments `epoch` and immediately wakes
    open scoped SSE streams to tear down.
-   `POST /api/v1/scope-tokens` — unscoped active human owner owning each
    requested scope (or its nearest existing ancestor); mints a root
    `ScopeToken` via `Store::mint_scope_token` (`<= 64` combined scopes, TTL
    `<= 24 h`). Forbids minting for another `human:*` principal to prevent
    standalone-Bearer impersonation.
-   `POST /api/v1/scope-tokens/attenuate` — unscoped active human owner
    supplying `parent_token` (may attenuate to another permitted `agent:*`
    actor, respecting multi-user agent owner namespaces and scope ownership), or
    a scope-bound caller self-attenuating its own bound token (strictly
    `actor == parent.actor`, clamped by primary credential write/expiry ceiling,
    and rejecting any new strict `/`-child write scope whose nearest existing
    descriptor below the covering parent write scope is owned by a different
    human or whose covering parent has no owning descriptor). Cross-actor child
    minting stays restricted to unscoped active human owners and trusted
    in-process callers holding the signing secret. Routes strictly through
    `Store::mint_scope_token` so child epochs come from live Store state (never
    caller-supplied future epochs), and re-verifies parent liveness, matching
    parent epochs, and child ownership/liveness after minting to close
    concurrent-bump races.

### Outbound Client

`HttpStoreClientConfig::with_scope_token` attaches a zeroized `BearerToken`
(`st1.*`) sent as a sensitive `X-Impromptu-Scope-Token` header on every
authenticated `HttpStoreBackend` HTTP request and SSE subscription (or callers
may pass the `st1.*` token directly as `HttpStoreClientConfig::auth`), with no
protocol-version change.

## 5. Runner Binding, `imp state scope` CLI & Remaining Rollout

-   **Runner & seeded-store reconciliation (`imp/`):** Turns bind to a Scope via
    `--scope-id <SCOPE_ID>` and/or `--scope-token-env <VAR>` (outbound
    `imp agent` peers also accept per-endpoint `scope_token_env` in
    `--states-config`, failing closed on unscoped endpoints when `--scope-id` or
    `--scope-token-env` is set). Scope-bound turns route sub-agents through
    `inproc://` with strictly attenuated live-epoch child tokens, and
    `IMP_STORE_SCOPE_TOKEN` is scrubbed alongside `IMP_STORE_ADMIN_TOKEN` and
    `IMP_STORE_AUTH_TOKEN` (including under wildcard passthrough in `imp` and
    `packages/shell/`). Non-whitespace colon-namespaced domain `scope_id` values
    (excluding `scope_id:*` and `//` schemes) in non-policy node bodies and
    table `scope_id` columns remain domain values, and seeded RBAC delegates
    `policy:scope:` writes to active human `Member+` callers matching the
    existing `ScopeDescriptor` owner (or nearest ancestor owner); top-level
    scope creation remains store-owner-only.
-   **Packages in a scope-bound turn:** In-process packages get no
    `PluginStoreHost` and no shared Store socket, so their tools reach the Store
    only through the host's scope-checked Store RPC. Tables declared in a
    sibling file such as `telemetry.db` are not created, because their rows
    carry no scope, so a scope-bound turn records no usage there. Package writes
    are refused, because they commit as `agent:plugin.<name>` rather than the
    token's actor. This guards Store tools only: an agent with shell or file
    access on the same machine can still open a local SQLite file directly, so
    use a remote `imp state --http` server where that matters.
-   **Owner CLI (`imp state scope`, `imp/src/cli/scope.rs`):** Targets local
    SQLite via `--state <PATH>` or remote `imp state --http` via `--url <URL>`
    (mutually exclusive with `--state`) plus required `--auth-token-env <VAR>`
    and optional `--allow-insecure-http` for non-loopback plaintext `http://`.
    Raw secrets are never accepted in `argv`. Subcommands:
    -   `imp state scope create <ID> [--owner <PRINCIPAL>] [--json]`
    -   `imp state scope show <ID> [--json]`
    -   `imp state scope bump-epoch <ID> [--json]`
    -   `imp state scope mint --actor <ACTOR> [--read <SCOPES>]
        [--write <SCOPES>] [--ttl-secs <N>]
        [--secret-env <VAR> | --secret-file <PATH>] [--json]`
        (comma-separated scopes; `--ttl-secs` is `1..=86400`, default `3600`;
        `--secret-env` and `--secret-file` apply only to local `--state`)
    -   `imp state scope set-policy <ID> <PKG> --policy <JSON_OR_@FILE>
        [--json]`
    -   `imp state scope get-policy <ID> <PKG> [--json]`
-   **Package policy propagation (`packages/`):** Fail-closed
    `policy:scope:<scope_id>:<pkg>` readers are wired in `shell`, `github`, and
    `cos`; extend to remaining packages as needed (for example `flywheel`).

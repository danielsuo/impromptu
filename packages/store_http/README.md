# `packages/store_http` (`impromptu_store_http`)

Domain-free, versioned HTTP/SSE server library for `impromptu_store`
(`default_enabled = false`). Depends strictly
on `impromptu_core`, `impromptu_store`, and existing workspace crates, with zero
SQLite, UI, or domain-pack dependencies.

See `specs/service-topology.md` §2 and §4.1
for the full wire and security contract.

## Surface

-   **Public probes & discovery:** `GET /healthz`, `GET /readyz` (minimal
    `{ ok, store_ok }`), `GET /.well-known/impromptu`, and `GET /api/hello`
    (`HelloResponse` v2 with configurable `ServerRole` defaulting to `"store"`,
    `store_api_prefix = "/api/v1"`, and `"none"` UI sentinels; never exposes
    `store_uid`, plugin inventory, or `mutable_tag_prefixes`).
-   **Authenticated peer API (`/api/v1/*` + `GET /api/auth/status`):**
    -   `POST /api/v1/commit` — atomic CAS commit with `client_op_id` dedupe and
        injected `CommitNormalizer`, `CommitValidator`, `GraphSchemaProvider`,
        and `ReadAuthorizer` hooks.
    -   `POST /api/v1/read`, `POST /api/v1/table_revs`, `POST /api/v1/query` —
        bounded reads, keyset cursor queries, `O(1)` table revisions, optional
        `fields` / `max_body_bytes` projection, and 6-part viewer-scoped weak
        `ETag` / `304 Not Modified`.
    -   `POST /api/auth/pair/start`, `POST /api/auth/pair/exchange`,
        `POST /api/auth/pair/web`, `POST /api/auth/token`,
        `POST /api/auth/session`, `GET /api/auth/devices`,
        `DELETE /api/auth/devices/{id}`, `POST /api/auth/logout`, and opt-in
        `GET /api/auth/remote-access` — `0600` `DeviceAuthStore` pairing,
        rotating Bearer tokens, `HttpOnly; SameSite=Lax` session cookies,
        immediate revocation, and read-only Tailscale probe.
    -   `GET /api/v1/ops/{client_op_id}` and
        `POST /api/v1/ops/{reserve,renew,complete,fail-unknown}` — 2-phase
        `op_dedupe` endpoints (`renew` delegates to an optional `OpRenewHandler`
        override, or `StoreBackend::renew_op` when unset).
    -   `POST /api/v1/leases/{acquire,renew,release}` — fenced
        `lease:<namespace>:<key>` CAS operations with server-clock TTL clamping,
        in-place release (never `DeleteNode`), and terminal `status:completed`.
    -   `POST /api/v1/blobs` and `PUT`/`GET`/`HEAD /api/v1/blobs/{sha256}` —
        content-addressed small blobs backed by `StoreBackend::file_action` and
        ACL-checked against `blob:<sha256>` `blob_ref` nodes.
    -   `POST /api/v1/tables/ensure`, `POST /api/v1/scratch`, and owner-only
        `POST /api/v1/admin/{export,prune-events}`.
    -   `GET /api/v1/events` — shared bounded `SseEventRing` fanout with
        per-viewer ACL filtering, `WatchFilter`, `Last-Event-ID` resume,
        deterministic `resync` signaling, fixed-interval `heartbeat`, and live
        credential revocation.
-   **Auth & CORS:** pluggable `AuthBackend` (`DenyAllAuthBackend` default,
    `HmacTokenAuthBackend`, `DigestTokenAuthBackend`) resolving distinct
    `Principal::Human` and `Principal::Agent` identities, strict Bearer-only
    CORS (never emitting `Access-Control-Allow-Credentials: true`), same-origin
    CSRF checks on cookie-bearing mutations, and `426 Upgrade Required` on
    unsupported `x-imp-protocol-version`.
-   **Outbound client (`HttpStoreBackend`):** `impl StoreBackend`
    (`is_remote_rpc() == true`) with validated `HttpStoreClientConfig`
    (`base_url` + optional `failover_urls`, redacted `BearerToken`, bounded
    timeouts, jittered `ReconnectBackoff`, `no_proxy()`, redirects disabled),
    `/api/hello` + `/api/auth/status` negotiation, fail-closed `HttpStoreError`
    mapping, idempotent `client_op_id` commit retries, chunked SSE streaming
    (`Last-Event-ID` resume + explicit `SseMessage::Resync`), and typed
    `ops/renew`, `leases/*`, and `blobs/*` helpers.

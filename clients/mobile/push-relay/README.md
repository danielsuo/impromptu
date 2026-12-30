# `push-relay` — Stateless E2EE Push Relay

`impromptu_push_relay` (`imp-push-relay`) is a standalone, zero-database Rust
service that forwards opaque push notifications from self-hosted Impromptu
instances to Apple Push Notification service (APNs HTTP/2) and Firebase Cloud
Messaging (FCM HTTP v1).

It intentionally lives in its own Cargo workspace outside the root `Cargo.toml`
so `core/`, `imp/`, `packages/`, and `clients/web/` never depend on it, and it never
depends on them. See `specs/mobile-native.md` for the full architecture and
client-side RFC 9180 HPKE encryption contract.

## Privacy & Security Model

-   **Zero user database:** No accounts, device tokens, `route_id`s, or sender
    URLs are persisted. All runtime state lives in bounded, ephemeral in-memory
    tables with deterministic TTL-first, LRU-second eviction.
-   **Unlinkable routing tokens:** `POST /v1/register` seals
    `{ v, platform, app_id, env, push_token, route_id, revoke_hash, iat, exp }`
    with `XChaCha20-Poly1305` (fresh 24-byte random nonce, `kid` bound in AAD)
    as `<kid>.<b64url(nonce || ciphertext || tag)>`. Registering the same raw
    device token twice yields distinct nonces, `relay_token`s, `route_id`s, and
    `revoke_secret`s so two servers cannot correlate a device.
-   **Key rotation & 30-day cap:** Tokens are sealed under
    `IMP_RELAY_ACTIVE_KID` and expire within at most 30 days (`2,592,000`
    seconds). Retain the prior `kid` alongside the new active `kid` for 30
    days, then remove it.
-   **Immediate revocation:** `POST /v1/revoke` checks
    `sha256(revoke_secret) == revoke_hash` in constant time and records
    `sha256(route_id)` in a bounded TTL tombstone cache until `exp`. Because the
    cache is in-memory, a restart clears tombstones; 30-day token expiry and
    on-device key deletion bound post-unpair exposure.
-   **Zero-PII limits & logs:** Rate-limit buckets are keyed by
    `sha256(route_id)` and `HMAC-SHA256(ephemeral_boot_salt, ip_prefix)` (`/32`
    IPv4, `/64` IPv6; `X-Forwarded-For` is walked right-to-left only when the
    immediate peer matches `IMP_RELAY_TRUSTED_PROXIES`). Logs and metrics hold
    only closed-enum aggregate counters (endpoint, platform, push kind, status,
    latency bucket) and table counts — never tokens, `route_id`s, secrets,
    ciphertexts, IPs, or sender URLs.
-   **Zero secrets in `argv`:** The CLI accepts only `--bind`, `--metrics-bind`,
    and `--check-config`. Keys load strictly from environment variables or
    `*_FILE` paths (setting both fails closed).

## HTTP API

All `POST` endpoints require `Content-Type: application/json`, enforce a
10-second body-read timeout (`400`), and reject unknown JSON fields. Every
response (including `404` and `405`) sets `Cache-Control: no-store` and
`X-Content-Type-Options: nosniff`.

-   `GET /healthz` — returns `200` with
    `{ "ok": true, "apns_configured": bool, "fcm_configured": bool }`.
-   `POST /v1/register` (`<= 16 KiB`) — accepts
    `{ v: 1, platform: "ios" | "android", app_id, env: "prod" | "sandbox",
    push_token, attestation? }`. Enforces the `app_id` allowlist (`403`) and the
    pluggable `AttestationVerifier` seam (`401`/`503`). Returns `200` with
    `{ relay_token, route_id, revoke_secret, expires_at }` (`expires_at` is Unix
    epoch milliseconds).
-   `POST /v1/send` (`<= 4096 B`) — accepts
    `{ v: 1, relay_token, msg_id, mode, priority?, ttl_secs?, collapse_key?,
    enc?, ct?, live_activity? }` and returns `202` (`{ "ok": true }`), `400`,
    `401`, `410` (`{ "error": "unregistered" }`), `413`, `429` (with
    `Retry-After`), `502`, or `503`. When set (except on `mode:
    "liveactivity"`), `collapse_key` is forwarded as
    `hex(sha256(route_id || 0x00 || collapse_key)[..16])` so one paired server
    cannot overwrite another server's notification on the same device.
    -   `mode: "e2ee"` — requires 65-byte uncompressed P-256 `enc` and HPKE `ct`
        (base64url, unpadded). Sends APNs `alert` (`mutable-content: 1`, generic
        `"Impromptu"` / `"New activity"` fallback, `imp` envelope) or data-only
        FCM (never a `notification` block).
    -   `mode: "wake"` — omits `enc`/`ct`; forwards only `{ v, mode, rid, mid }`
        as an APNs `alert` or data-only FCM message.
    -   `mode: "silent"` — omits `enc`/`ct`; sends APNs `background`
        (`apns-priority: 5`, `content-available: 1`) or Android `NORMAL`
        priority data-only wake, subject to the stricter hourly silent cap.
    -   `mode: "liveactivity"` (iOS only) — requires `live_activity: { event:
        "update" | "end", timestamp?, content_state, stale_date?,
        dismissal_date?, relevance_score? }` and sends to APNs topic
        `<app_id>.push-type.liveactivity`; `collapse_key` is omitted (no
        `apns-collapse-id` header is sent).
-   `POST /v1/revoke` (`<= 4096 B`) — accepts `{ relay_token, revoke_secret }`
    and returns `200` (`{ "ok": true }`) or `401`.
-   `GET /metrics` (only on optional `IMP_RELAY_METRICS_BIND`, never mounted on
    the public router) — Prometheus text exposition of aggregate counters.

## Configuration

At least one upstream provider (APNs or FCM) must be configured. Environment
upstream URLs strictly require `https://`.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Variable | Default | Description |
|---|---|---|
| `IMP_RELAY_SEALING_KEYS` / `_FILE` | required | Comma- or newline-separated `<kid>:<key>` (64-char hex or base64 32-byte key) |
| `IMP_RELAY_ACTIVE_KID` | sole `kid` | Active sealing `kid` (required when `> 1` key is set) |
| `IMP_RELAY_TOKEN_TTL_SECS` | `2592000` | Sealed token TTL in seconds (`1..=2592000`) |
| `IMP_RELAY_ALLOWED_APP_IDS` | `is.suo.impromptu` | Comma-separated allowed bundle IDs / package names |
| `IMP_RELAY_BIND` | `127.0.0.1:8080` | Public HTTP listen address |
| `IMP_RELAY_METRICS_BIND` | unset | Optional separate listen address for `GET /metrics` |
| `IMP_RELAY_TRUSTED_PROXIES` | empty | Comma-separated IPs/CIDRs trusted for `X-Forwarded-For` |
| `IMP_RELAY_ATTESTATION_MODE` | `optional` | `optional` or `required` (fails closed unless a verifier is wired) |
| `IMP_RELAY_APNS_KEY_ID` | unset | Apple Developer APNs key ID (required if APNs enabled) |
| `IMP_RELAY_APNS_TEAM_ID` | unset | Apple Developer team ID (required if APNs enabled) |
| `IMP_RELAY_APNS_P8` / `_FILE` | unset | PKCS#8 PEM contents of the APNs `.p8` P-256 auth key |
| `IMP_RELAY_APNS_PROD_URL` | `https://api.push.apple.com` | APNs production base URL (`https://`) |
| `IMP_RELAY_APNS_SANDBOX_URL` | `https://api.sandbox.push.apple.com` | APNs sandbox base URL (`https://`) |
| `IMP_RELAY_FCM_SERVICE_ACCOUNT_JSON` / `IMP_RELAY_FCM_SERVICE_ACCOUNT_FILE` | unset | Firebase service-account JSON (`>= 2048`-bit RSA key) |
| `IMP_RELAY_FCM_BASE_URL` | `https://fcm.googleapis.com` | FCM HTTP v1 base URL (`https://`) |
| `IMP_RELAY_ROUTE_BURST_PER_MIN` | `30` | Per-route burst bucket capacity per minute |
| `IMP_RELAY_ROUTE_DAILY_LIMIT` | `500` | Per-route daily bucket capacity per 24 hours |
| `IMP_RELAY_ROUTE_SILENT_PER_HOUR` | `4` | Per-route hourly ceiling for `silent` pushes |
| `IMP_RELAY_IP_PER_MIN` | `120` | Per-IP-prefix bucket capacity per minute |
| `IMP_RELAY_MAX_TOMBSTONES` | `100000` | Max revocation tombstone entries |
| `IMP_RELAY_MAX_ROUTE_BUCKETS` | `100000` | Max per-route rate-limit entries |
| `IMP_RELAY_MAX_IP_BUCKETS` | `100000` | Max per-IP-prefix rate-limit entries |
| `IMP_RELAY_UPSTREAM_TIMEOUT_MS` | `10000` | Upstream request timeout in ms (`1..=60000`) |
| `IMP_RELAY_LOG_INTERVAL_SECS` | `60` | Aggregate JSON log interval (`0` disables periodic logs) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

## Build, Test & Production Deployment

Build the TLS-enabled release binary with Cargo (the Cargo build enables
`reqwest`'s default `rustls` TLS backend, HTTP/2 ALPN, and
`rustls-platform-verifier`; minimal `scratch` containers must include OS CA
root certificates):

```sh
cargo test --manifest-path clients/mobile/push-relay/Cargo.toml
cargo clippy --manifest-path clients/mobile/push-relay/Cargo.toml --all-targets -- -D warnings
cargo build --release --manifest-path clients/mobile/push-relay/Cargo.toml --bin imp-push-relay
```

To provision and run in production behind a TLS-terminating reverse proxy or
container host (such as Cloud Run, Fly.io, or a small VPS):

1.  Create an APNs auth key (`.p8`) in Apple Developer (Keys -> Apple Push
    Notifications service) and note the key ID and team ID.
2.  Create a Firebase service-account JSON key with the Firebase Cloud Messaging
    API enabled (no analytics SDK is needed).
3.  Generate a 32-byte sealing key into a `0600` secret file (never commit it):
    `printf 'k1:%s\n' "$(openssl rand -hex 32)" > /run/secrets/sealing.keys`.
4.  Mount the three secrets via `*_FILE` (or your host's secret manager env
    vars), set `IMP_RELAY_TRUSTED_PROXIES` to your ingress proxy CIDR, wire
    `GET /healthz` for health checks, and verify with
    `imp-push-relay --check-config` before starting.
5.  To enforce Apple App Attest or Play Integrity in production, embed
    `impromptu_push_relay::RelayState::with_deps` with an `AttestationVerifier`
    implementation and set `IMP_RELAY_ATTESTATION_MODE=required`.

# Impromptu State

State server crates consolidated under `state/`, backing `imp state` 1-to-1.
Rust crate names, binary names, and `plugin.toml` logical names stay stable
across the move.

| Directory | Crate | Plugin | Purpose |
| --- | --- | --- | --- |
| `state/store/` | `impromptu_store` | `store` | Domain-free, tag-native `Node`/`Edge`/`StoreEvent` graph, CAS, typed ORM (`store_table!`), Scoped State, `StoreRouter`/`StoreWatcher`, `ProtectedWrites`, and `MemoryBackend` (`default = []` zero-SQLite leaf). Opt-in `sqlite` feature enables SQLite WAL `SqliteBackend`, `impromptu-store`, and `store_cli`. Includes colocated `state/store/skills/store/` and `state/store/verifiers/contract_matrix.toml`. See `state/store/README.md`. |
| `state/http/` | `impromptu_store_http` | `store_http` | Opt-in, domain-free versioned HTTP/SSE Store server and outbound client (`StoreHttpServer`, `HttpStoreBackend`, `AuthBackend`, device auth/pairing, OIDC, Tailscale, scoped tokens, invites, weak `ETag`s, fenced leases, blobs, and ACL-filtered `SseEventRing`) over `impromptu_core` and `impromptu_store`. See `state/http/README.md`. |
| `state/postgres/` | `impromptu_postgres_store` | `postgres_store` | Opt-in pure-Rust PostgreSQL `StoreBackend` (`impromptu-postgres-store`, `[contracts] store = 1`) with multi-tenant `scope` isolation, atomic CAS, `JSONB`+GIN graph & ORM storage, advisory-locked migrations, backup/mirror/cutover, and `LISTEN`/`NOTIFY` push. See `state/postgres/README.md`. |

## Common commands

```sh
# Build the SQLite OOP Store daemon and CLI
cargo build -p impromptu_store --features sqlite --bin impromptu-store --bin store_cli

# Run State crate tests
cargo test -p impromptu_store --features sqlite
cargo test -p impromptu_store_http
cargo test -p impromptu_postgres_store

# Run self-contained Store and Postgres verifiers
./state/store/verifiers/verify.sh
./state/postgres/verifiers/verify.sh
```

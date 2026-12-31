---
title: One-Click Free-Tier Cloud Deployment, Zero-SSH Auth & Live State Migration
status: active
summary: One-click AWS, GCP, and Azure free-tier deployment with tuned PostgreSQL 16, zero-SSH Tailscale and one-time pairing, in-browser provider auth, zero-downtime state mirror and cutover, Workbench and demo UI launcher, and three-tier anti-staleness verification.
updated: 2026-12-30
---

# One-Click Free-Tier Cloud Deployment, Zero-SSH Auth & Live State Migration

Decision-complete, open-source engineering specification for deploying Impromptu
(`imp`) in one click to the **AWS**, **GCP**, and **Azure** free tiers backed by
**PostgreSQL 16**, connecting with **zero SSH**, authenticating model and agent
providers (**Claude**, **Codex**, **AGY**, **Gemini**, **OpenCode**, and generic
OpenAI/Anthropic/ACP runtimes) directly in the browser, upgrading in place or
migrating across machines, tiers, and clouds via streaming **`imp state mirror`
-> `imp state migrate --cutover`**, driving the entire lifecycle from
Impromptu's **Welcome / Demo UI** and **`Settings -> Cloud & Migration`**, and
keeping every template, image, free-tier SKU, and provider CLI auth contract
evergreen through **three-tier anti-staleness verification**.

**Status:** Active (anchored 1:1 to shipped `HEAD` primitives in
`state/postgres/src/`, `state/http/src/`,
`packages/services/src/`, `packages/{claude,codex,gemini,acp}/`,
`packages/workbench/ui/`, `imp/src/{cli,store_server,supervise,host_commands}`,
`install.sh`, and `.github/workflows/{ci,release,ui-bundle}.yml`). Every new
type, CLI flag, route, command, template, or Store node not yet present at
`HEAD` is marked `[planned]`.

**Conventions:** `MUST`, `MUST NOT`, `SHOULD`, and `MAY` follow RFC 2119. Paths
cite current `HEAD` locations (`core/`, `imp/`, `clients/web/`, `skills/`,
`packages/*`, and `imp state`; see [`packages.md`](./packages.md)).

Pair with [`packages.md`](./packages.md),
[`self-update-and-hot-reload.md`](./self-update-and-hot-reload.md),
[`service-topology.md`](./service-topology.md), [`store.md`](./store.md),
[`tailscale.md`](./tailscale.md), [`plugin-setup.md`](./plugin-setup.md),
[`self-hosting-tiers.md`](./self-hosting-tiers.md),
[`multi-user.md`](./multi-user.md),
[`multiplayer-and-durable-turns.md`](./multiplayer-and-durable-turns.md),
[`agent-runtimes.md`](./agent-runtimes.md),
[`agentic-calculus.md`](./agentic-calculus.md),
[`visual-style.md`](./visual-style.md), [`workbench.md`](./workbench.md),
[`mobile-native.md`](./mobile-native.md), and [`offline.md`](./offline.md).

--------------------------------------------------------------------------------

## 1. Executive Summary, Goals, Non-Goals & `HEAD` Grounding

### 1.1 Three Core User Journeys

1.  **Zero-to-Cloud in Under Three Minutes (Demo or README Visitor):** A
    first-time user opens the interactive Impromptu demo (or repository README),
    chooses either **"Try Demo"** or **"Set up on Cloud (Free Tier)"**, clicks
    **AWS Free Tier**, **GCP Always-Free**, or **Azure Free Tier**, accepts the
    defaults (optional Tailscale auth key for zero open ports, or zero-account
    one-time pairing link), opens the resulting HTTPS URL, authenticates
    `Claude`, `Codex`, `AGY`, or `Gemini` directly inside the browser onboarding
    wizard, and lands in a live PostgreSQL-backed Workbench without opening a
    terminal or generating an SSH key.
2.  **Laptop-to-Cloud Graduation (`imp state mirror` -> `--cutover`):** An
    existing local `imp` user opens `Settings -> Cloud & Migration` (or runs
    `imp state mirror` + `imp state migrate --cutover`), launches a free-tier
    cloud target, pastes the pairing link or Tailscale URL, watches live
    replication reach `lag_events == 0` with a green **SHA-256 Parity Verified**
    badge, optionally opts into end-to-end encrypted credential transfer, clicks
    **Cutover**, and jumps straight into the cloud Workbench with active turns
    resumed and the local Store preserved read-only for 1-click rollback.
3.  **Zero-Pain Scale-Up & Cross-Cloud Mobility:** When a user outgrows `1 GiB`
    RAM, promotes from local PostgreSQL to managed RDS / Azure Flexible Server /
    Neon / Supabase, moves before a 12-month free tier expires, or switches
    between AWS, GCP, and Azure, the exact same `postgres_store` schema and
    `imp state mirror` -> `imp state migrate --cutover` state machine moves all
    state with sub-20-second drain downtime and instant 1-command `--rollback`.

### 1.2 Shipped `HEAD` Primitives Reused Directly

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Layer | `HEAD` Module (Post-`W5` Target) | Shipped Primitive Reused | Delta Specified in `specs/cloud.md` (`[planned]`) |
|---|---|---|---|
| **PostgreSQL Store** | `state/postgres/src/{backend,config,schema,listen,tokio_driver}.rs` (`packages/postgres-store`) | Pure-Rust `PostgresBackend` (`tokio-postgres` + `rustls`), `SslMode`, `ChannelBindingMode`, `PoolerMode` (Direct/Neon/Supabase/TxPooler), 9 `CORE_TABLES` + dynamic `store_tables`, advisory-locked `run_migrations`, `LISTEN/NOTIFY` | Shared 1 GiB PG 16 tuning drop-in; explicit `N <-> N+1` additive migration compatibility floor (`min_reader_schema_version`) in `store_meta` |
| **Mirror, Cutover & Backup** | `state/postgres/src/{mirror,mirror_tables,cutover,backup}.rs` (`packages/postgres-store`) | Streaming `store/export` mirror (`MirrorWatermark` under `__mirror__:<scope>`, `validate_argv_url_no_password`, `NulSanitizationCounts`, `--redact-secrets` mode fence), `run_cutover`/`run_rollback` (`load_strict_postgres_env_file`, `CutoverManifest`), locked `pg_dump` `run_backup` | Universal `imp state mirror` (`sqlite://`, `postgres://`, `https://` any-to-any + `--follow` continuous tail + `--status` with `lag_events`/`lag_ms`/`bytes_synced` + 7-section `imp-state-parity-v1` SHA-256 digest) and `imp state migrate --cutover`/`--rollback` wired to `system:maintenance` drain |
| **Pairing, Cookies & Tailscale** | `state/http/src/{auth,device_auth,device_auth_handlers,tailscale,handlers}.rs`, `imp/src/cli/pair.rs` (`state/http`, `imp/`) | `DeviceAuthStore` (`0600` `devices.db` outside Store trees, domain-separated SHA-256, `subtle::ConstantTimeEq` `ct_eq`, `MAX_PAIR_FAILED_ATTEMPTS = 5`, `/api/auth/pair/web`), `SESSION_COOKIE_NAME`/`DEVICE_COOKIE_NAME`, `TailscaleServeUnixListener`, `TailscaleWhoisIdentity`, `Tailscale-Funnel-Request` block, `/readyz`, `/.well-known/impromptu` | Mode A first-owner Tailscale identity CAS claim (`TailscaleOwnerLogin` pin); Mode B `256-bit` `15-min` single-use bootstrap token (`DOMAIN_CLOUD_PAIR`), `HttpOnly; Secure; SameSite=Strict` (`__Host-` at `/`), zero-burn on `GET`, global 5-attempt lockout, `imp pair --regenerate --cloud-bootstrap` |
| **Secrets & Provider Auth** | `packages/services/src/{secrets,plugin_setup,plugin_setup/{auth,onboarding,verify}}.rs`, `packages/{claude,codex,gemini,acp}/` (`imp/`, provider `packages/*`) | `SecretStore` (`0600` ChaCha20-Poly1305 `secrets.vault` + HKDF-SHA256 `secrets.key`, `OneWayGate`, `Zeroizing`), `plugin_setup/auth.rs` scrubbed PGID executor (`challenge.verification_url`/`user_code`, `SENSITIVE_LINE_MARKERS`), live `setup.verify`, `[setup]` manifests for `claude`, `codex`, `gemini`, `acp` (`agy`, `gemini`, `opencode`, `muse`) | Path C PGID+port+state-pinned headless loopback OAuth callback bridge (`POST /api/plugins/{name}/setup/auth/callback`, zero SSRF, zero token logging) + volatile `P-256` HPKE-sealed envelope (`ENC_ALG_HPKE_P256_AES256GCM`) for Direct-Store secrets/callbacks and opt-in migration secret sync |
| **Supervision & Self-Update** | `imp/src/{supervise,host_commands,store_server,cli/{setup,upgrade}}.rs`, `packages/services/src/auto_update*.rs`, `install.sh`, `.github/workflows/release.yml` | `imp up`, `imp state --http --backend postgres --database-url-file`, `imp upgrade [--check\|--status\|--rollback\|--version <TAG>]`, `slots/{current,lkg,lkg.prev}`, `lease:system:self_update`, `upgrade.*` host commands, 4-target release archives + `SHA256SUMS` | Ed25519 `SHA256SUMS.sig` signing & verification, cloud `[upgrade]` profile (`mode = "release_artifact"`, `allow_source_build = false`), 3-slot disk cap, monthly egress/RAM/disk `system:cloud_health` reporter |
| **Workbench & Demo UI** | `packages/workbench/ui/{provider_onboarding,settings,versions,omnibox,shell,sync_engine}.ts`, `clients/mobile/rust` `demo.sqlite` (`packages/workbench/ui`) | `ProviderSetupReport`/`ProviderAuthSessionView` onboarding & `Settings -> Providers`, `Settings -> Paired Devices`, `Settings -> Versions & Updates`, `demoMode` + deterministic `demo.sqlite`, `@imp/components` & `@imp/core/commands` | Top-level Welcome **"Try Demo" / "Set up on Cloud (Free Tier)"** header & 4-step `<imp-drawer>` launcher, `Settings -> Cloud & Migration` (`launch`, `connect`, live `mirror` + parity badge, gated `cutover`/`rollback`), Path C loopback paste UI, Command Palette entries |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 1.3 Alignment with `specs/packages.md` & `specs/service-topology.md`

All cloud, auth, migration, UI, and verifier deliverables MUST obey every
boundary invariant in [`packages.md`](./packages.md) (`INV-PKG-01..18`) and
[`service-topology.md`](./service-topology.md) (`INV-TOPO-01`):

-   **Strict depth-1 star DAG (`INV-PKG-01`, `INV-PKG-02`, `INV-PKG-04`):**
    `core/src/state/` receives only the pure, zero-I/O streaming JCS parity
    hasher (`core::state::parity` `[planned]`). No package crate gains an
    `impromptu_turn`, `imp`, `ui`, or sibling-package edge. `0` new external
    Cargo crates are introduced (all TLS, PostgreSQL, AEAD, ECDH/HPKE, Ed25519,
    HKDF, SHA-256, constant-time, and zeroization primitives reuse workspace
    `tokio-postgres`, `tokio-postgres-rustls`, `rustls` with `aws-lc-rs`,
    `chacha20poly1305`, `aes-gcm`, `p256`, `hkdf`, `hmac`, `sha2`, `subtle`, and
    `zeroize`).
-   **Passive `imp state` & credential-free `imp ui` (`INV-TOPO-01`,
    `INV-UPD-10`):** `imp state` NEVER spawns cloud CLIs, provider auth
    subprocesses, or background mirror workers; orchestration runs inside the
    CLI (`imp state {mirror,migrate}`) or `imp agent` host commands
    (`state.mirror_*`, `state.migrate_*`, `cloud.*`, `setup.*`) supervised by
    `imp up --supervised` under `systemd`. Static `imp ui` holds zero database
    credentials, zero secret-vault keys, and zero pairing digests.
-   **Zero-crate static `tools/deploy/cloud/`:** `tools/deploy/cloud/` contains
    strictly
    declarative cloud templates, `cloud-init`, PostgreSQL/systemd/Caddy config
    files, `manifest.json`, and deterministic template rendering (`0`
    `Cargo.toml`, `0` `.rs` files, `0` runtime coupling from `core/`). All files
    export verbatim to the public GitHub repository with zero internal symbols.
-   **Canonical UI primitives (`INV-PKG-12`, `INV-PKG-16`):** All Workbench
    cloud surfaces use `@imp/components` (`<imp-drawer>`, `<imp-confirm-gate>`,
    `<imp-select>`, `<imp-button>`, `<imp-badge>`, `<imp-callout>`,
    `<imp-toast>`; zero raw `<dialog>`/`<select>` or `window.confirm()`) and
    dispatch commands via `@imp/core/commands` (`cmd:<clientOpId>`).

### 1.4 Non-Goals

-   **No on-box Rust or TypeScript compilation on cloud VMs:** Free-tier `1 GiB`
    VMs install and upgrade strictly from signed pre-built release archives;
    `rustc`, `cargo`, and `build-essential` are never installed by `cloud-init`.
-   **No hosted multi-tenant SaaS control plane:** One-click buttons deploy
    directly into the user's own AWS, GCP, or Azure account with zero
    Impromptu-operated relay, proxy, or telemetry phone-home.
-   **No automatic cloud-API provisioning from inside `imp`:** Launching from
    the UI emits or runs (via `@lead` or copy-paste) the parameterized
    `tools/deploy/cloud/launch.sh` script backed by the user's local `aws`,
    `gcloud` + `terraform`, or `az` CLI (no S3 template mirror or browser
    console redirects); `imp` never asks for or stores user AWS IAM, GCP, or
    Azure subscription credentials.
-   **No plain-HTTP remote operation or automatic Tailscale Funnel:** Remote
    pairing, provider auth, and Store access require HTTPS (Tailscale TLS or
    Caddy ACME TLS). Public unauthenticated Funnel remains blocked (`403`).
-   **No serverless container-only deployment (Lambda / Cloud Run / Container
    Apps) in v1:** Persistent VM + disk + PostgreSQL preserves local CLI agent
    runtimes (`claude`, `codex`, `agy`, `gemini`), `0600` secret vaults,
    workspaces, and durable turns without cold-start eviction.

--------------------------------------------------------------------------------

## 2. Free-Tier Architecture & 1-Click Cloud Templates

### 2.1 Repository Layout (`tools/deploy/cloud/` `[planned]`)

```text
tools/deploy/cloud/
  manifest.json                  # Canonical parameter/SKU/region/release catalog (read by UI & CI)
  release-signing-key.pub        # Pinned Ed25519 SPKI public key verifying SHA256SUMS.sig
  cloud-init.yaml.tmpl           # Single shared 1 GiB hardened cloud-init template
  postgresql-1gib.conf           # Tuned PostgreSQL 16 drop-in for 1 GiB RAM VMs
  systemd/
    impromptu.service            # Hardened systemd unit running `imp up --supervised` as `imp`
    impromptu-backup.service     # Daily verified `pg_dump` via in-process `imp state backup`
    impromptu-backup.timer       # OnCalendar=*-*-* 03:17:00 UTC + RandomizedDelaySec=900
    impromptu-health.service     # Writes RAM/swap/disk/monthly-egress snapshot to run/cloud_health.json
    impromptu-health.timer       # OnBootSec=2m, OnUnitActiveSec=5m
  caddy/
    Caddyfile.tmpl               # Mode B Auto-TLS reverse proxy (127.0.0.1:7700, query-stripped logs)
  render.py                      # Pure stdlib Python renderer & `--check` determinism verifier
  provider-cli-lock.json         # Latest canary-verified provider CLI semvers & auth contract hashes
  launch.sh                      # Unified --provider aws|gcp|azure entrypoint (local or standalone)
  lib.sh                         # Shared Ed25519 release preflight & secret-file helpers
  aws/
    cloudformation.yaml          # AWS Free Tier CloudFormation template (EC2 + local PG or RDS, <= 51,200 B)
    launch.sh                    # Idempotent AWS CLI v2 wrapper (cloudformation deploy --template-file)
  gcp/
    main.tf                      # GCP Always-Free e2-micro + 30 GiB pd-standard Terraform module
    variables.tf                 # Validated inputs (region allowlist, disk type guard, connect/PG mode)
    outputs.tf                   # Instance URL, egress budget metadata, clean teardown hint
    launch.sh                    # Idempotent local gcloud + Terraform wrapper (zero-SSH output)
  azure/
    main.bicep                   # Source-of-truth Bicep template (B1s + local PG or Flexible B1ms)
    azuredeploy.json             # Deterministically compiled ARM template (`az bicep build` parity)
    launch.sh                    # Idempotent Azure CLI wrapper (az deployment group create --template-file)
```

All three cloud templates embed or fetch the exact same rendered
`cloud-init.yaml.tmpl` payload (passing only a minimal cloud-specific
`/etc/impromptu/cloud-provider.env` stub containing `IMP_CLOUD_PROVIDER`
[`aws|gcp|azure`], `IMP_CONNECT_MODE` [`tailscale|pairing`], `IMP_POSTGRES_MODE`
[`local|rds|flexible|external`], `IMP_PUBLIC_DOMAIN`, `IMP_EGRESS_CAP_MB`, and
`IMP_FREE_TIER_EXPIRES_MONTHS`), eliminating three-way bootstrap divergence.

### 2.2 Shared 1 GiB RAM Hardened `cloud-init` Profile (`tools/deploy/cloud/cloud-init.yaml.tmpl`)

#### Base Image & Binary Architecture

-   **OS:** Ubuntu 24.04 LTS (`noble`), providing `glibc 2.39` (matching
    `IMP_MIN_GLIBC_MAJOR=2` / `IMP_MIN_GLIBC_MINOR=39` in `install.sh`),
    `postgresql-16`, `openssl 3.0+`, `systemd 255`, `unattended-upgrades`,
    `zram-tools` / kernel `zram`, and `ufw` from official distro repositories.
-   **Target triple auto-selection:** `uname -m` maps `x86_64` ->
    `imp-<tag>-x86_64-unknown-linux-gnu.tar.gz` and `aarch64` ->
    `imp-<tag>-aarch64-unknown-linux-gnu.tar.gz` (matching
    `.github/workflows/release.yml`).
-   **Fail-closed signed pre-built binary install:**
    1.  Fetch `SHA256SUMS` and `SHA256SUMS.sig` (`[planned]` 64-byte raw Ed25519
        signature produced in `.github/workflows/release.yml`) over HTTPS
        (`--proto '=https' --tlsv1.2 -fsSL`) from
        `https://github.com/danielsuo/impromptu/releases/download/<tag>/`
        (pinned release tag in `manifest.json`, never floating unverified
        `HEAD`).
    2.  Verify `openssl pkeyutl -verify -pubin -inkey
        /etc/impromptu/release-signing-key.pub -rawin -in SHA256SUMS -sigfile
        SHA256SUMS.sig` BEFORE reading `SHA256SUMS` or fetching the tarball.
    3.  Fetch `imp-<tag>-<triple>.tar.gz`, verify exact entry hash via
        `sha256sum -c --strict`, audit archive entries (reject absolute paths,
        `..`, symlinks, hardlinks, setuid bits, and special devices), unpack
        `${PKG_NAME}/bin/imp` with
        `--strip-components=1 --no-same-owner --no-same-permissions` into
        `/var/lib/impromptu/slots/<tag>/` (owned `imp:imp`, `bin/imp` `0755`),
        run `/var/lib/impromptu/slots/<tag>/bin/imp --version` smoke check, and
        atomically symlink `slots/current -> <tag>` and `slots/lkg -> <tag>`.
    4.  **Zero on-box compilation:** `cloud-init` MUST NEVER invoke `cargo`,
        `rustc`, `gcc`, `npm run build`, or `install.sh --from-source`/`--head`.

#### 1 GiB RAM Budget, `zram` & 2 GiB Swapfile

Every free-tier VM provides `1,024 MiB` physical RAM. `cloud-init` configures
tiered swap **before** installing packages or starting PostgreSQL:

1.  **Compressed RAM tier (`zram0`):** `256 MiB` uncompressed limit,
    `comp_algorithm = zstd`, swap `priority = 100` (absorbs fast transient
    working-set spikes without disk I/O latency).
2.  **Disk swapfile tier (`/var/swap/impromptu.swap`):** `2,048 MiB` (`2 GiB`),
    allocated cleanly (`dd if=/dev/zero bs=1M count=2048 status=none`),
    permissions `0600` (`root:root`), `mkswap`, `swapon --priority 10`,
    persisted in `/etc/fstab`, with `/etc/sysctl.d/99-impromptu-1gib.conf`
    setting `vm.swappiness = 20`, `vm.vfs_cache_pressure = 100`, and
    `vm.dirty_background_bytes = 16777216` / `vm.dirty_bytes = 67108864`
    (prevents sudden page-cache writeback stalls on burstable disks).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Component | Steady-State RSS Target | Hard `systemd` Limit | `OOMScoreAdjust` | Notes |
|---|---:|---:|---:|---|
| Linux kernel + `systemd` + `journald` | `<= 130 MiB` | `SystemMaxUse=128M`, `RuntimeMaxUse=16M` | default | `snapd`, `multipathd`, `modemmanager`, `packagekit` disabled/masked to reclaim `~90 MiB` |
| `postgresql@16-main.service` *(local PG mode)* | `<= 220 MiB` | `MemoryHigh=288M`, `MemoryMax=352M` | `-500` | Masked & stopped when `IMP_POSTGRES_MODE != local` (frees `~220 MiB` on RDS/Flexible/external) |
| `impromptu.service` (`imp up`: `state` + `ui` + `agent`) | `<= 205 MiB` | `MemoryHigh=576M`, `MemoryMax=704M` | `-200` (`state`), `0` (`agent`) | Bounded Tokio worker threads (`IMP_TOKIO_WORKER_THREADS=2` `[planned]`), bounded SSE ring & stmt cache |
| `tailscaled` *(Mode A)* **or** `caddy` *(Mode B)* | `<= 45 MiB` | `MemoryMax=128M` | `-100` | Mutually exclusive at boot; unused daemon is not started |
| Transient CLI child (`claude`/`codex`/`agy`/`gemini`) | `0 MiB` idle (`150-320 MiB` burst) | Sub-scope inside `impromptu.service` + swap/zram | `+300` | `NODE_OPTIONS=--max-old-space-size=384` for Node-based CLIs; OOM-killed first, never PG or `imp state` |
| **Combined Idle Total (Local PG Mode)** | **`<= 600 MiB`** | `1,024 MiB` RAM + `256 MiB` zram + `2,048 MiB` swap | — | `>= 420 MiB` free + reclaimable page cache at idle; `0` OOM kills under mirror + active turn |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

#### Canonical Low-RAM PostgreSQL 16 Configuration (`tools/deploy/cloud/postgresql-1gib.conf`)

Installed at `/etc/postgresql/16/main/conf.d/99-impromptu-1gib.conf` when
`IMP_POSTGRES_MODE=local`:

```text
# Impromptu 1 GiB RAM PostgreSQL 16 profile (specs/cloud.md §2.2)
listen_addresses = '127.0.0.1'
port = 5432
unix_socket_directories = '/var/run/postgresql'
password_encryption = 'scram-sha-256'

# Memory bounds (strictly sized for 1 GiB VM + co-located imp triad)
shared_buffers = 128MB
work_mem = 4MB
maintenance_work_mem = 32MB
autovacuum_work_mem = 16MB
effective_cache_size = 384MB
temp_buffers = 4MB
huge_pages = off
max_connections = 20
superuser_reserved_connections = 2

# Worker & parallelism bounds (1-2 burstable vCPUs)
max_worker_processes = 2
max_parallel_workers = 0
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
autovacuum_max_workers = 1

# WAL, checkpoint & storage safety (30-64 GiB persistent disk)
wal_level = replica
wal_buffers = 4MB
wal_compression = zstd
min_wal_size = 64MB
max_wal_size = 256MB
checkpoint_timeout = 15min
checkpoint_completion_target = 0.9
synchronous_commit = on
fsync = on
full_page_writes = on

# Diagnostics (zero credential/statement-literal logging)
log_min_duration_statement = 1000
log_checkpoints = on
log_lock_waits = on
log_statement = 'none'
```

-   **Storage-aware planner tuning:** `cloud-init` appends
    `random_page_cost = 1.1` and `effective_io_concurrency = 200` on SSD volumes
    (AWS `gp3`, Azure `Premium_LRS`), and `random_page_cost = 2.0` /
    `effective_io_concurrency = 2` on GCP `pd-standard`.
-   **Authentication & database bootstrap:** `pg_hba.conf` permits strictly
    `local all postgres peer` and
    `host impromptu impromptu 127.0.0.1/32 scram-sha-256` (zero `trust`, zero
    `md5`, zero non-loopback entries). `cloud-init` creates non-superuser role
    `impromptu` (`NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION`) with a
    32-byte CSPRNG password, database `impromptu` owned by `impromptu`
    (`TEMPLATE template0 ENCODING 'UTF8' LOCALE_PROVIDER libc LC_COLLATE
    'C.UTF-8' LC_CTYPE 'C.UTF-8'`), writes
    `IMP_POSTGRES_URL=postgres://impromptu:<pw>@127.0.0.1:5432/impromptu?sslmode=disable`
    (or `sslmode=verify-full&sslrootcert=<ca_path>` for RDS / Flexible Server /
    external PG) atomically into `/var/lib/impromptu/config/postgres.env`
    (`0600`, `imp:imp`, accepted directly by `load_strict_postgres_env_file`),
    and sets `[store.postgres]` in `config.toml` with `max_connections = 8`,
    `statement_cache_capacity = 64`, `listen = true`, `schema = "public"`,
    `scope = "default"` (leaving `10` non-superuser slots — `1` dedicated
    `LISTEN` session plus `9` for live `imp state mirror` and `pg_dump` backups
    — and `2` `superuser_reserved_connections` inside `max_connections = 20`).
-   **Single canonical schema everywhere:** Local PG 16, AWS RDS PG 16, Azure
    Flexible Server PG 16, and external Neon/Supabase PG all run the identical
    `impromptu_postgres_store` DDL (`store_migrations`, `store_meta`, `nodes`,
    `node_tag_index`, `edges`, `events`, `blobs`, `store_tables`, `op_dedupe`,
    and dynamic `store_tables` ORM tables;
    `state/postgres/src/schema.rs`).

#### Non-Root User, Persistent Volume Layout & `systemd` / OS Hardening

-   **Dedicated non-root user:** `imp:imp` (`useradd --system --user-group
    --home-dir /var/lib/impromptu --shell /usr/sbin/nologin`); zero `sudoers`
    entries, zero membership in `adm`, `docker`, or `wheel`.
-   **Idempotent persistent mount (`/var/lib/impromptu`):** When a separate data
    block device with `LABEL=impromptu-data` (or unformatted attached data disk)
    is present, `cloud-init` formats `ext4 -L impromptu-data` **only if `blkid`
    reports no existing filesystem**, mounts at `/var/lib/impromptu`
    (`defaults,noatime,nofail`), and preserves existing data on re-attach. On
    single-volume free-tier topologies (30 GiB EBS / 30 GiB `pd-standard` / 64
    GiB `Premium_LRS` tier `P6`), `/var/lib/impromptu` lives on the persistent
    volume (`Retain` / non-auto-delete option documented per cloud) with local
    PostgreSQL `data_directory = '/var/lib/impromptu/postgresql/16/main'` so one
    directory tree holds 100% of durable state:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Path under `/var/lib/impromptu` | Owner & Mode | Contents & Isolation Contract |
|---|---|---|
| `config/config.toml` | `imp:imp` `0600` (dir `0700`) | Credential-free runtime config (`[store]`, `[store.postgres]`, `[store.http]`, `[ui]`, `[upgrade]`) |
| `config/postgres.env` | `imp:imp` `0600` | Strict `IMP_POSTGRES_*` env file loaded via `EnvironmentFile=` (never in `argv` or `config.toml`) |
| `auth/` | `imp:imp` `0700` (files `0600`) | `instance_id`, `devices.db`, `invites.db`, `scoped_tokens.db` (outside all Store trees; SHA-256 digests only) |
| `secrets/` | `imp:imp` `0700` (files `0600`) | `secrets.vault` (ChaCha20-Poly1305 AEAD), `secrets.key` (32-byte HKDF-SHA256 root), `secrets.meta.json` |
| `provider-homes/{claude,codex,agy,gemini,opencode}/` | `imp:imp` `0700` (files `0600`) | Persistent per-provider CLI OAuth state (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, scoped `XDG_CONFIG_HOME`) |
| `cli-bin/` | `imp:imp` `0755` | User-confirmed (`DoorClass::OneWay`) on-demand provider CLI installs (`PATH`-prepended for `imp` only) |
| `slots/{<tag>,current,lkg,lkg.prev}/` | `imp:imp` `0755` | Immutable release slots + atomic symlinks (`<= 3` retained slots; zero in-place binary overwrite) |
| `postgresql/16/main/` | `postgres:postgres` `0700` | Local PostgreSQL 16 cluster (present only when `IMP_POSTGRES_MODE=local`) |
| `backups/` | `imp:imp` `0700` (files `0600`) | Daily verified compressed `pg_dump` backups (`keep = 5`) and `cutover-<run_id>/manifest.json` bundles |
| `workspaces/` | `imp:imp` `0700` | Agent working directories and `attachments/` (`IMP_ATTACHMENTS_DIR`) |
| `run/` | `imp:imp` `0700` (sockets `0600`) | `supervise.sock`, `tailscale-store.sock`, `update_journal.json`, `mirror_state.json`, `migration_state.json`, `cloud_health.json`, `egress_meter.json` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

-   **`systemd` unit hardening (`tools/deploy/cloud/systemd/impromptu.service`):**
    Runs `ExecStart=/var/lib/impromptu/slots/current/bin/imp up --supervised
    --config /var/lib/impromptu/config/config.toml` with `User=imp`,
    `Group=imp`, `EnvironmentFile=/var/lib/impromptu/config/postgres.env`,
    `UMask=0077`, `NoNewPrivileges=yes`, `ProtectSystem=strict`,
    `ProtectHome=yes`, `ReadWritePaths=/var/lib/impromptu`, `PrivateTmp=yes`,
    `PrivateDevices=yes`, `ProtectKernelTunables=yes`,
    `ProtectKernelModules=yes`, `ProtectKernelLogs=yes`,
    `ProtectControlGroups=yes`, `ProtectClock=yes`, `ProtectHostname=yes`,
    `RestrictSUIDSGID=yes`, `RestrictRealtime=yes`, `RestrictNamespaces=yes`,
    `LockPersonality=yes`, `CapabilityBoundingSet=`, `AmbientCapabilities=`,
    `RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6`,
    `SystemCallArchitectures=native`, `SystemCallFilter=@system-service
    ~@privileged ~@resources ~@mount ~@swap ~@reboot ~@module`,
    `LimitNOFILE=16384`, `TimeoutStopSec=25s` (exceeds `15 s`
    `maintenance_drain`), `Restart=on-failure`, and `RestartSec=3s`.
-   **Automatic security updates & host network hardening:**
    -   `unattended-upgrades` enabled strictly for
        `${distro_id}:${distro_codename}-security` with
        `Unattended-Upgrade::Automatic-Reboot "false"` and a
        `/var/run/reboot-required` flag surfaced in `system:cloud_health` /
        `Settings -> Cloud & Migration` (never killing active turns mid-flight).
    -   `ufw` enabled default-deny incoming (`0` allowed ports in Mode A;
        strictly `80/tcp` and `443/tcp` in Mode B; `0` `22/tcp` public rule).
    -   Host `nftables` / `iptables` egress filter blocks link-local cloud
        metadata and Azure WireServer access from `imp` and all spawned child
        processes while preserving distro DNS and NTP resolvers: accepts
        strictly `skuid systemd-resolve` to `169.254.169.254:53` (UDP/TCP) and
        `168.63.129.16:53` (UDP/TCP), and `skuid {systemd-timesync, _chrony}` to
        `169.254.169.254:123` (UDP), then drops all remaining non-`root` UID
        packets (`skuid != 0` — covering 100% of `imp` UID traffic and all TCP
        `80`/`443`/`32526` connections) to `169.254.169.254/32`,
        `169.254.170.2/32`, `fd00:ec2::254/128`, and Azure WireServer
        `168.63.129.16/32`. Neither `imp` nor any spawned agent CLI can query
        cloud instance metadata, WireServer goal-state, or IAM role tokens,
        while GCE/Azure system DNS (`getent hosts`) and clock sync keep working.
    -   `cloud-init` executes with `set -euo pipefail` (never `set -x` around
        secret material), scrubs `/run/impromptu-bootstrap/` (`tmpfs`) via
        `shred -u` on `EXIT` trap, and sets `0600` on
        `/var/log/cloud-init*.log`.

### 2.3 Three-Cloud 1-Click Templates Overview

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Cloud | Deploy Script | Free-Tier Compute & Disk | Free-Tier PostgreSQL 16 Options | Network Firewall (Mode A vs. Mode B) | Free-Tier Duration |
|---|---|---|---|---|---|
| **AWS** | `tools/deploy/cloud/aws/launch.sh` (`aws cloudformation deploy --template-file`, `cloudformation.yaml`) | `t3.micro` default or `t2.micro` (`1 GiB` RAM, `30 GiB` encrypted `gp3` EBS; optional ARM `t4g.micro`) | **`local`** (tuned PG 16 on VM, default) **or** **`rds`** (Free-Tier RDS PG 16 `db.t4g.micro` / `db.t3.micro`, `20 GiB` Single-AZ, `PubliclyAccessible: false`, no autoscale) | **Mode A:** `0` inbound SG rules. **Mode B:** strictly `80/tcp` + `443/tcp`. (`0` `22/tcp`; RDS SG allows `5432/tcp` from `imp` EC2 SG only.) | **12 months** (classic Free Tier: `750 h/mo` EC2 + `750 h/mo` RDS + `30 GiB` EBS + `20 GiB` RDS + `750 h/mo` 1 IPv4; or up to 6-mo / `$200` credit on new Free Plan) |
| **GCP** | `tools/deploy/cloud/gcp/launch.sh` (local `gcloud` + Terraform, `tools/deploy/cloud/gcp/`) | `e2-micro` (`2` shared vCPU, `1 GiB` RAM, `30 GiB` **`pd-standard`** disk) in `us-west1`, `us-central1`, or `us-east1` | **`local`** (tuned PG 16 on VM, default) **or** **`external`** (user-supplied `postgres://` URL via hidden prompt into `0600` `postgres.env`, e.g. Neon/Supabase free tier with `sslmode=verify-full`; no always-free Cloud SQL) | **Mode A:** `0` inbound VPC firewall rules. **Mode B:** strictly `tcp:80,443` on tag `imp-cloud`. (`0` public `tcp:22`.) | **Always Free** (1 non-preemptible `e2-micro`/mo, `30 GB-mo` `pd-standard`, **`1 GB/mo` North America egress** excl. China/Australia) |
| **Azure** | `tools/deploy/cloud/azure/launch.sh` (`az deployment group create --template-file`, `azuredeploy.json`) | `Standard_B1s` (`1` vCPU, `1 GiB` RAM, `64 GiB` tier `P6` `Premium_LRS` disk; regional B-series v2 allowlist option) | **`local`** (tuned PG 16 on VM, default) **or** **`flexible`** (Free-Tier Azure Database for PostgreSQL Flexible Server `Standard_B1ms` Burstable, PG 16, `32 GiB`, `autoGrow: Disabled`, `sslmode=verify-full`) | **Mode A:** `0` inbound allow NSG rules. **Mode B:** strictly `80/tcp` + `443/tcp`. (`0` `22/tcp`; Flexible PG locked to VM `/32` or opt-in private VNet.) | **12 months** (`750 h/mo` `B1s`, `2 x 64 GiB` `P6` `Premium_LRS` SSD, `750 h/mo` `B1ms` PG + `32 GiB` storage, `750 h/mo` 1 public IPv4, `15 GB/mo` egress) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 2.4 Per-Cloud Template Contracts

#### AWS Free Tier (`tools/deploy/cloud/aws/cloudformation.yaml`)

-   **Deploy Script:** `tools/deploy/cloud/aws/launch.sh` (or `launch.sh`
    `--provider aws --region <r> --postgres-mode <local|rds>`
    `--instance-type <sku> --connect-mode <tailscale|pairing>`).
    Downloads and Ed25519-verifies the version-pinned `cloudformation.yaml`
    published by `.github/workflows/release.yml` (recorded in `SHA256SUMS` and
    `manifest.json`), enforces `<= 51,200` bytes so
    `aws cloudformation deploy --template-file` uploads directly with zero S3
    bucket or mirror, and passes parameters (including `NoEcho` secrets) via a
    `0600` `--parameter-overrides file://` JSON file shredded on exit (AWS CLI
    v2 required; rendered EC2 `UserData` stays strictly `<= 14 KiB` raw under
    EC2's `16 KiB` cap; zero secret parameters ever appear in `argv`).
-   **Parameters (all have working defaults for true 1-click deploy):**
    -   `InstanceType`: `String`, default `t3.micro`,
        `AllowedValues: [t3.micro, t2.micro, t4g.micro]` (`t2.micro` covers
        legacy accounts or regions where `t3.micro` is outside the classic free
        tier).
    -   `UbuntuAmiId`: `AWS::SSM::Parameter::Value<AWS::EC2::Image::Id>`,
        default
        `/aws/service/canonical/ubuntu/server/24.04/stable/current/amd64/hvm/ebs-gp3/ami-id`
        (paired `arm64` SSM parameter mapped via CloudFormation
        `Condition: IsArm64` when `t4g.micro` is selected — never stale
        hardcoded AMI IDs).
    -   `PostgresMode`: `String`, default `local`,
        `AllowedValues: [local, rds]`.
    -   `RdsInstanceClass`: `String`, default `db.t4g.micro`,
        `AllowedValues: [db.t4g.micro, db.t3.micro]` (used only when
        `PostgresMode == rds`).
    -   `TailscaleAuthKey`: `String`, default `""`, `NoEcho: true` (non-empty
        selects Mode A `0`-port Tailscale; empty selects Mode B Auto-TLS +
        one-time pairing link).
    -   `TailscaleHostname`: `String`, default `imp`,
        `AllowedPattern: ^[a-z0-9]([a-z0-9-]{0,30}[a-z0-9])?$`.
    -   `TailscaleOwnerLogin`: `String`, default `""` (optional exact tailnet
        login pin for shared tailnets).
    -   `DomainName`: `String`, default `""` (optional custom domain for Mode
        B).
    -   `BudgetAlertEmail`: `String`, default `""` (when non-empty, creates an
        `AWS::Budgets::Budget` monthly cost alert at `$1.00 USD` with 80% actual
        and 100% forecasted email notifications; AWS first budget is free).
    -   `RetainStorageOnDelete`: `String`, default `true`,
        `AllowedValues: [true, false]`.
-   **Resources & Guardrails:**
    -   Dedicated minimal VPC + 2 subnets (required by `AWS::RDS::DBSubnetGroup`
        without costing anything) + Internet Gateway (**zero** NAT Gateway,
        **zero** ALB/NLB, **zero** Elastic IP left unattached, **zero** paid
        Secrets Manager secrets — when `PostgresMode == rds`, uses `NoEcho` /
        free SSM Standard `SecureString` and a tight least-privilege instance
        role deleted post-bootstrap or scoped to a single parameter ARN;
        **zero** CloudWatch Detailed Monitoring).
    -   `AWS::EC2::Instance`: `30 GiB` encrypted `gp3` root/data volume,
        `MetadataOptions: { HttpEndpoint: enabled, HttpTokens: required,
        HttpPutResponseHopLimit: 1 }` (IMDSv2 mandatory).
    -   `AWS::EC2::SecurityGroup` (`ImpSecurityGroup`): when
        `Condition: UseTailscale` is true, `SecurityGroupIngress: []` (`0`
        inbound ports); when `Condition: UsePairing` is true, strictly `80/tcp`
        and `443/tcp` from `0.0.0.0/0` and `::/0`.
    -   `AWS::RDS::DBInstance` (`Condition: UseRds`): `Engine: postgres`,
        `EngineVersion: "16"`, `AllocatedStorage: "20"`, `StorageType: gp3` (no
        `MaxAllocatedStorage` so storage autoscaling never crosses `20 GiB`),
        `MultiAZ: false`, `PubliclyAccessible: false` (prevents both exposure
        and a billable second public IPv4), `StorageEncrypted: true`,
        `BackupRetentionPeriod: 7`, `DeletionProtection: false` (with
        `DeletionPolicy: Snapshot` when `RetainStorageOnDelete == true`),
        `VPCSecurityGroups: [!Ref ImpRdsSecurityGroup]` permitting `5432/tcp`
        solely from `SourceSecurityGroupId: !Ref ImpSecurityGroup`, wired to
        `imp` with
        `sslmode=verify-full&sslrootcert=/etc/impromptu/aws-rds-global-bundle.pem`.
    -   `Outputs`: `WorkbenchUrl`
        (`https://<TailscaleHostname>.<tailnet>.ts.net` in Mode A, or one-time
        `https://<host>/?pair=<256-bit-token>` signaled via HTTPS
        `WaitConditionHandle` in Mode B after `/readyz == 200` and Caddy TLS
        issuance), `ConnectMode`, `PostgresMode`, and `FreeTierNotice`.

#### GCP Always-Free Tier (`tools/deploy/cloud/gcp/`)

-   **Deploy Script:** `tools/deploy/cloud/gcp/launch.sh` (or `launch.sh`
    `--provider gcp --region <r> --postgres-mode <local|external>`
    `--connect-mode <tailscale|pairing>`), running directly via local `gcloud`
    and `terraform >= 1.9.0` (supports `--dry-run`, `--destroy`,
    `--no-retain-storage`, and `--state-dir`; standalone piped mode persists
    `0600` `terraform.tfstate` under
    `${XDG_STATE_HOME:-$HOME/.local/state}/impromptu/cloud/gcp/<project>-<name>/`).
-   **Validated Inputs (`variables.tf` — fail closed against non-free SKUs):**
    -   `region`: default `"us-west1"`, Terraform `validation` enforces
        `contains(["us-west1", "us-central1", "us-east1"], var.region)` unless
        `allow_paid_sku = true`.
    -   `zone`: default `"us-west1-b"` (derived from `region` when omitted).
    -   `machine_type`: default `"e2-micro"` (enforced `== "e2-micro"` unless
        `allow_paid_sku = true`).
    -   `boot_disk_type`: default `"pd-standard"` (strictly rejects
        `pd-balanced` and `pd-ssd`, which are **not** Always-Free, unless
        `allow_paid_sku = true`).
    -   `boot_disk_size_gb`: default `30` (enforced `<= 30` unless
        `allow_paid_sku = true`).
    -   `boot_image`:
        `"projects/ubuntu-os-cloud/global/images/family/ubuntu-2404-lts-amd64"`
        (rolling official LTS image family, never a deprecated dated image).
    -   `network_tier`: default `"STANDARD"` (configurable `"PREMIUM"` with cost
        notice), single attached ephemeral external IPv4 (no unattached static
        IP and **zero** Cloud NAT gateway, which carries an hourly fee; Mode A
        blocks all inbound traffic via empty VPC ingress rules + host `ufw`).
    -   `postgres_mode`: default `"local"`, allowed `["local", "external"]`.
        When `"external"`, `launch.sh` accepts `DATABASE_URL` (from a `0600` env
        file or silent `read -r -s` TTY prompt — matching `ENV_DATABASE_URL` in
        `state/postgres/src/config.rs`, e.g. Neon or Supabase free
        tier;
        never placed in `argv`, Terraform plaintext outputs, or public
        metadata), validates TLS (`sslmode=require|verify-ca|verify-full`,
        leveraging `PoolerMode` auto-detection in `config.rs`), and writes the
        normalized `IMP_POSTGRES_URL` strictly into `0600`
        `/var/lib/impromptu/config/postgres.env`. Cloud SQL is intentionally not
        offered as a free-tier toggle because GCP has no Always-Free Cloud SQL
        tier.
    -   `tailscale_auth_key` (`sensitive = true`, default `""`),
        `tailscale_hostname` (default `"imp"`), `tailscale_owner_login` (default
        `""`), `domain_name` (default `""`), `billing_account_id` +
        `budget_alert_email` (optional; creates a `$1.00 USD`
        `google_billing_budget` alert at 50%, 80%, and 100%).
-   **Firewall, VM Hardening & Zero-SSH Output:**
    -   Dedicated firewall rule created **only** when
        `connect_mode == "pairing"` (`allow tcp:80,443` targeting network tag
        `imp-cloud`); **zero** inbound rules in `tailscale` mode; **zero**
        `0.0.0.0/0` `tcp:22` rule; Shielded VM (`enable_secure_boot = true`,
        `enable_vtpm = true`, `enable_integrity_monitoring = true`),
        `enable-oslogin = "TRUE"`, `block-project-ssh-keys = "TRUE"`, and
        minimal VM service account with zero broad cloud-platform scopes.
    -   In Mode B, `cloud-init` posts the ready `https://<host>/?pair=<token>`
        once to namespace `impromptu/pairing_url` guest attribute (readable only
        by project IAM holders with `compute.instances.getGuestAttributes`);
        `launch.sh` polls until present, prints the clickable link directly in
        the terminal, and immediately deletes the guest attribute (with an on-VM
        15-minute `systemd-run --on-active=15m` self-delete backstop).
-   **Explicit 1 GB/Month Egress-Budget Guardrails:**
    -   Inbound traffic to GCE (including downloading `imp` releases, `apt`
        security updates, and incoming LLM streaming responses) is free; only
        **outbound** responses count toward the `1 GB/mo` (`1,024 MiB`)
        Always-Free North America egress allowance.
    -   `impromptu-health.timer` samples primary NIC cumulative `tx_bytes`
        (handling reboot counter resets via `boot_id` ledger in
        `/var/lib/impromptu/run/egress_meter.json`, resetting on the 1st of each
        calendar month in `America/Los_Angeles` matching GCP billing cycles) and
        publishes `egress_used_bytes`, `egress_cap_bytes` (`1_073_741_824`), and
        `egress_state` to `system:cloud_health`:
        -   `normal` (`< 750 MiB`): full operation; Caddy `zstd`/`gzip`,
            immutable content-hashed UI bundles, and 6-part weak `ETag` `304`
            responses (`state/http/src/etag.rs`) keep routine daily
            chat/Workbench usage around `5-20 MiB/day`.
        -   `warning` (`750..899 MiB`): raises a calm `InboxNode` + badge in
            `Settings -> Cloud & Migration` explaining remaining monthly free
            egress and excess rate (`~$0.08-$0.12/GB`).
        -   `conserve` (`>= 900 MiB`, default enabled on GCP, toggleable in
            `Settings -> Cloud & Migration`): pauses background non-essential
            outbound blob transfers and verbose trace exports while keeping
            interactive Workbench, Tailscale, auth, and user-initiated
            `imp state mirror` / `migrate` completely unblocked (warning before
            starting an outbound cross-cloud blob mirror that exceeds remaining
            free egress).

#### Azure Free Tier (`tools/deploy/cloud/azure/`)

-   **Deploy Script:** `tools/deploy/cloud/azure/launch.sh` (or `launch.sh`
    `--provider azure --region <r> --postgres-mode <local|flexible>`
    `--instance-type <sku> --connect-mode <tailscale|pairing>`). Downloads and
    Ed25519-verifies the version-pinned `azuredeploy.json` (`main.bicep`
    compiles deterministically to `azuredeploy.json`, gated in CI) and runs
    `az deployment group create --template-file ... --parameters @<0600 file>`
    with zero Azure Portal redirect or S3 mirror.
-   **Parameters:**
    -   `vmSize`: `string`, default `'Standard_B1s'`,
        `@allowed(['Standard_B1s', 'Standard_B2pts_v2', 'Standard_B2ats_v2'])`
        (`Standard_B1s` `1` vCPU / `1 GiB` RAM default; v2 SKUs available for
        regions restricting `B1s` free-tier placement).
    -   `osDiskSizeGB`: `int`, default `64` (`@minValue(33)`, `@maxValue(64)`),
        `storageAccountType: 'Premium_LRS'` (tier `P6`, matching Azure's
        12-month `2 x 64 GiB P6` free-tier managed disk allowance and supported
        by `Standard_B1s` and `Standard_B2{pts,ats}_v2`; `<= 32 GiB` billable
        `P4` is excluded and billable `StandardSSD_LRS` `E6` is rejected unless
        `allowPaidSku == true`),
        `deleteOption: 'Detach'` default (configurable `'Delete'`).
    -   `imageReference`: `Canonical` / `ubuntu-24_04-lts` / `server` (or
        `server-arm64` for `Standard_B2pts_v2`) / `latest` (rolling Gen2 Ubuntu
        24.04 LTS; Gen1 uses `server-gen1`).
    -   `postgresMode`: `string`, default `'local'`,
        `@allowed(['local', 'flexible'])`.
    -   `flexibleNetworkMode`: `string`, default `'vm-ip-only'`,
        `@allowed(['vm-ip-only', 'private-vnet'])`. When
        `postgresMode == 'flexible'`, provisions
        `Microsoft.DBforPostgreSQL/flexibleServers` with
        `sku: { name: 'Standard_B1ms', tier: 'Burstable' }`, `version: '16'`,
        `storage: { storageSizeGB: 32, autoGrow: 'Disabled' }`,
        `backup: { backupRetentionDays: 7, geoRedundantBackup: 'Disabled' }`,
        `highAvailability: { mode: 'Disabled' }`, SCRAM-SHA-256 auth, and
        `sslmode=verify-full` (DigiCert Global Root G2). `'vm-ip-only'`
        restricts the Flexible Server firewall strictly to the VM's single `/32`
        IPv4 (`$0.00/mo`, avoiding the `~$0.50/mo` Azure Private DNS Zone
        charge); `'private-vnet'` sets `publicNetworkAccess: 'Disabled'` with
        delegated subnet + Private DNS Zone and clearly labels the `~$0.50/mo`
        DNS zone.
    -   `tailscaleAuthKey`: `@secure() string = ''`, `tailscaleHostname`:
        `string = 'imp'`, `tailscaleOwnerLogin`: `string = ''`, `domainName`:
        `string = ''`, `budgetAlertEmail`: `string = ''` (creates a
        `$1.00 USD/mo` `Microsoft.Consumption/budgets` resource at 80% actual
        and 100% forecasted when set).
    -   `adminPublicKey`: optional SSH public key (auto-generated discarded or
        user-provided for ARM Linux schema compliance while
        `disablePasswordAuthentication: true` and NSG keeps `22/tcp` closed).
-   **Networking & Zero-SSH Output:**
    -   `Microsoft.Network/networkSecurityGroups`: `0` custom inbound allow
        rules in Mode A (only Azure default deny-internet); strictly `80/tcp`
        and `443/tcp` in Mode B; `0` `22/tcp`. Zero Azure Bastion, zero NAT
        Gateway, zero Load Balancer, single Standard static IPv4 (`750 h/mo`
        free for 12 months).
    -   `outputs`: `workbenchUrl` (Tailscale HTTPS URL in Mode A, or one-time
        pairing link / `az vm run-command invoke` retrieval command in Mode B),
        `connectMode`, `postgresMode`, and `freeTierNotice`.

### 2.5 Honest Free-Tier Eligibility, Cost Guardrails & Clean Teardown

Impromptu MUST display plain-spoken, non-promotional eligibility facts in both
the README and UI launcher cards before the user clicks deploy:

1.  **One instance per account fills the allowance:** Running **two** `t3.micro`
    or `B1s` VMs concurrently consumes `750 hours` in ~15 days; running a second
    GCP `e2-micro` bills normal rates. Each launcher card states: *"Free for 1
    always-on instance per eligible account; verify active free-tier eligibility
    in your cloud billing console."*
2.  **Duration & post-expiry expectations:**
    -   **GCP (`e2-micro` + `30 GiB pd-standard` + `local` PG 16):** Always Free
        (requires billing account on file; does not expire at month 12; egress
        above `1 GB/mo` or regions outside `us-west1`/`us-central1`/`us-east1`
        are billed; check current GCP Free Tier terms for static IPv4 policies).
    -   **AWS (`t3.micro`/`t2.micro` + `local` or `rds`
        `db.t4g.micro`/`db.t3.micro`):** 12 months from AWS account creation on
        the classic Free Tier (`~$10-13/mo` EC2 + EBS + IPv4 after month 12,
        plus `~$14-16/mo` if RDS is enabled; Mode A supports IPv6-only VPC
        subnets post-month-12 to avoid the `~$3.65/mo` IPv4 charge). Accounts
        opened under AWS's credit-based Free Plan draw down promotional credits
        (up to 6 months) and require checking remaining credit balance in AWS
        Billing -> Free Tier.
    -   **Azure (`Standard_B1s` + `local` or `flexible` `Standard_B1ms`):** 12
        months from Azure Free Account signup (`~$9-12/mo` VM + P6 disk + IP
        after month 12, plus `~$13-16/mo` if Flexible Server is enabled).
3.  **Zero hidden-bill resources by construction:** Every template forbids NAT
    Gateways, Bastion hosts, Load Balancers, storage autoscaling, Multi-AZ
    standbys, geo-redundant backups, paid secret-manager keys, custom KMS CMKs,
    paid log ingestion agents, and secondary public IPv4 addresses.
4.  **`$1.00/mo` budget alarm + Month-11 migration nudge:** Setting
    `BudgetAlertEmail` wires a native `$1.00/mo` actual/forecasted alert at
    deploy time. On 12-month tiers (`IMP_FREE_TIER_EXPIRES_MONTHS=12`),
    `system:cloud_health` raises a dismissible `InboxNode` 30 days before the
    deploy anniversary with a 1-click shortcut to
    `Settings -> Cloud & Migration` (e.g. mirror & cut over to GCP Always-Free,
    local laptop, or a chosen paid tier).
5.  **One-command teardown:** Deleting the CloudFormation stack, running
    `terraform destroy` in `tools/deploy/cloud/gcp`, or deleting the Azure
    resource
    group removes 100% of billable resources (with explicit opt-in data disk /
    final snapshot retention clearly noted).

--------------------------------------------------------------------------------

## 3. Zero-SSH Connection & Pairing Security Model

Across both connection modes, `imp ui` binds strictly to `127.0.0.1:7700` and
`imp state --http` binds strictly to `127.0.0.1:7710` (plus Unix domain socket
for local `imp agent` IPC); neither process ever binds `0.0.0.0` or `::`. All
external traffic enters exclusively through either `tailscaled` (Mode A) or
Caddy 2 (Mode B).

### 3.1 Mode A (Default / Recommended — 0 Public Ports via Tailscale)

Selected whenever `TailscaleAuthKey` is provided (and pre-selected in the UI
launcher):

1.  **Zero-`argv` join:** `cloud-init` installs `tailscale` from Tailscale's
    GPG-pinned official Ubuntu 24.04 repository, writes `TailscaleAuthKey` to
    `0600` `/run/impromptu-bootstrap/ts.key` (`tmpfs`), invokes `tailscale up
    --auth-key=file:/run/impromptu-bootstrap/ts.key
    --hostname="${IMP_TS_HOSTNAME:-imp}" --ssh=false --accept-routes=false`, and
    immediately runs `shred -u /run/impromptu-bootstrap/ts.key` (one-off,
    pre-authorized keys are recommended so the key burns itself in Tailscale's
    control plane simultaneously).
2.  **Automatic tailnet HTTPS over `SO_PEERCRED` Unix socket (`0` exposed
    ports):** `imp state --http` (and host `/api/*` auth endpoints) binds a
    `TailscaleServeUnixListener` (`state/http/src/tailscale.rs`, `0600`
    `/var/lib/impromptu/run/tailscale-ui.sock` for the unified host router —
    preferred so `/api/plugins/*`, `/api/cloud/*`, `/api/state/*`,
    `/api/auth/*`, and `/readyz` all share one `SO_PEERCRED`-verified Unix
    listener — or `0600` `/var/lib/impromptu/run/tailscale-store.sock` in pure
    Direct-Store split mode). `cloud-init` configures `tailscale serve --bg
    --https=443 unix:/var/lib/impromptu/run/tailscale-ui.sock` (or, in pure
    Direct-Store split mode where `setup.*`/`cloud.*`/`state.*` run as Store
    commands, routes `--set-path=/stores/default`, `--set-path=/api/auth`,
    `--set-path=/.well-known/impromptu`, and `--set-path=/readyz` to
    `unix:/var/lib/impromptu/run/tailscale-store.sock` and
    `--set-path=/ http://127.0.0.1:7700` strictly for unauthenticated static UI
    assets), publishing `https://imp.<tailnet>.ts.net` (or the assigned MagicDNS
    label reported by `tailscale status --json`) with an automatic Let's Encrypt
    certificate while the cloud firewall keeps **zero** open inbound ports.
    `Tailscale-Funnel-Request` headers are unconditionally rejected with
    `403 Forbidden` (`TAILSCALE_FUNNEL_HEADER` guard in `tailscale.rs`).
3.  **Tailscale identity verification & atomic first-owner claim:**
    -   `store.http` enables `TailscaleIdentityConfig` `[HEAD]`, authenticating
        requests **exclusively** via `ConnectInfo<TailscaleUnixPeerCred>`
        (`SO_PEERCRED` `peer_cred.uid == cfg.expected_daemon_uid.unwrap_or(0)`,
        matching `authenticate_tailscale_unix_request` in
        `state/http/src/tailscale.rs`) paired with live
        `query_tailscaled_whois` over `/var/run/tailscale/tailscaled.sock`
        (`TailscaleWhoisIdentity`, cross-checking any `Tailscale-User-Login`
        header case-insensitively). **TCP loopback (`127.0.0.1`) is NEVER
        trusted for Tailscale identity headers:** any `Tailscale-User-*` header
        arriving over TCP loopback or from a non-`expected_daemon_uid` Unix peer
        is stripped and rejected (`401`/`403`), preventing co-located processes
        (including spawned `imp agent` shell children running as UID `imp`) from
        forging `Tailscale-User-Login` to escalate to `human:owner`.
    -   Tagged device peers without a human `Tailscale-User-Login` (e.g.
        `tagged-devices`) MUST NOT auto-claim ownership
        (`403 E_TAILSCALE_HUMAN_REQUIRED`).
    -   If `TailscaleOwnerLogin` is configured, only an exact case-insensitive
        match on `Tailscale-User-Login` MAY claim `human:owner`; all other
        tailnet logins receive `403 E_TAILSCALE_OWNER_MISMATCH` (mandatory
        recommendation on shared/org tailnets).
    -   If `TailscaleOwnerLogin` is empty (personal tailnet default) and
        `store_members` has zero owners, the first verified human
        `Tailscale-User-Login` atomically inserts itself as `Owner` in
        `store_members` via single-winner CAS and mints a paired `Owner` browser
        session in `DeviceAuthStore` (`__Host-imp_ui_session` /
        `__Host-imp_ui_device`, `HttpOnly; Secure; SameSite=Strict`). All
        subsequent distinct tailnet users are denied (`403`) unless invited via
        `InviteStore` ([`multi-user.md`](./multi-user.md)).
    -   If the tailnet has MagicDNS or HTTPS certificates disabled, `cloud-init`
        still joins the tailnet, reports the exact `RemoteAccessState` with a
        direct link to `https://login.tailscale.com/admin/dns` (matching
        [`tailscale.md`](./tailscale.md)), and retries `tailscale serve` until
        enabled.

### 3.2 Mode B (Zero-Account Fallback — Auto-TLS + One-Time Pairing Link)

Selected automatically when `TailscaleAuthKey` is omitted (requires zero
third-party accounts and zero owned domains):

1.  **Auto-TLS termination (`tools/deploy/cloud/caddy/Caddyfile.tmpl`):**
    -   Caddy 2 binds `80/tcp` (ACME HTTP-01 challenge + `308` redirect to HTTPS
        only) and `443/tcp` (TLS 1.2/1.3, automatic renewal), reverse-proxying
        to `127.0.0.1:7700` with `trusted_proxies` locked to `127.0.0.1/32` and
        explicit `X-Forwarded-Proto: https` + sanitized `X-Forwarded-For`.
        Access logs explicitly strip URI query strings so `?pair=` never touches
        disk.
    -   **Deterministic hostname resolution (zero plain-HTTP fallback):**
        1.  If `DomainName` is non-empty, obtain a standard Let's Encrypt /
            ZeroSSL certificate for `<DomainName>`.
        2.  Else attempt an automatic ACME `shortlived` profile certificate for
            the VM's public IPv4 address (Caddy native IP-certificate ACME).
        3.  Else fall back to `<a-b-c-d>.sslip.io` (Public Suffix List domain
            resolving deterministically to `a.b.c.d`, eligible for per-label
            Let's Encrypt issuance without hitting shared-domain rate limits).
        4.  If ACME fails (e.g. DNS not yet propagated for `DomainName`), retry
            with bounded backoff and refuse pairing over plain HTTP
            (`INV-CLOUD-05`).
    -   Security headers on all responses:
        `Strict-Transport-Security: max-age=31536000`,
        `Referrer-Policy: no-referrer`, `X-Content-Type-Options: nosniff`,
        `X-Frame-Options: DENY`, `Cross-Origin-Opener-Policy: same-origin`, and
        strict `Content-Security-Policy` with zero external origins.
2.  **Cryptographic One-Time Pairing Token (`[planned]` extension to
    `DeviceAuthStore`):**
    -   **Generation:** `imp pair --cloud-bootstrap --ttl 900` generates
        `32` bytes (`256` bits, `OPAQUE_TOKEN_BYTES = 32`) from the OS CSPRNG,
        encodes as `43`-char unpadded `base64url` (`^[A-Za-z0-9_-]{43}$`), and
        persists **only** `SHA-256("imp-cloud-pair-v1:" || raw_bytes)` inside
        `/var/lib/impromptu/auth/devices.db` (`0600` in `0700` `auth_dir`,
        validated outside all Store trees via
        `validate_auth_dir_outside_stores`) alongside `created_at_ms`,
        `expires_at_ms = created_at_ms + 900_000`
        (`CLOUD_BOOTSTRAP_PAIR_TTL_SECS = 900`, `15 min`),
        `failed_attempts = 0`, `max_failed_attempts = 5`
        (`MAX_PAIR_FAILED_ATTEMPTS`), `state = "active"`, `scope = Owner`, and
        `principal = "human:owner"`.
    -   **Link format & zero-leak browser redemption:**
        `https://<host>/?pair=<43-char-token>` (with `#pair=<43-char-token>`
        fragment also accepted).
        -   `GET /?pair=...` and `HEAD /?pair=...` **NEVER** burn or validate
            the token server-side (preventing chat/browser prefetch bots from
            consuming the link) and return `Cache-Control: no-store, private` +
            `Referrer-Policy: no-referrer` with zero external subresources.
        -   The first synchronous inline bootstrap statement strips the token
            from the address bar and browser history via
            `history.replaceState(null, '', '/')` into a closure-local variable,
            skips auto-submit when `Sec-Purpose` / `document.prerendering`
            indicates prefetch, and submits `POST /api/auth/pair/web` with
            `Content-Type: application/json`, same-origin
            `Origin: https://<host>`, and body `{ "code": "<43-char-token>",
            "mode": "cloud_bootstrap", "device_label": "<UA summary>",
            "platform": "web" }`.
        -   When pasted into a local or demo Impromptu instance's **"Connect
            Cloud Target"** box (§6), the token is exchanged via
            `POST /api/auth/pair/exchange` for rotating Bearer credentials
            stored in local `SecretStore` (or opens the cloud URL directly to
            establish the owner browser cookie).
    -   **Constant-time verification & atomic single-use burn:** Under the
        exclusive `devices.db` lock, the handler rejects non-HTTPS requests
        (`400 E_TLS_REQUIRED`), checks `now_ms < expires_at_ms`
        (`401 E_PAIR_CODE_EXPIRED`) and `state == "active"`
        (`401 E_PAIR_CODE_USED` or `423 E_PAIR_LOCKED_OUT`), computes
        `candidate = SHA-256("imp-cloud-pair-v1:" || code)`, compares against
        the stored digest via `subtle::ConstantTimeEq` (`ct_eq`), and on match
        atomically marks `state = "redeemed"`, `redeemed_at_ms = now_ms`, zeros
        the stored offer slot, `fsync`s `devices.db`, records `human:owner` in
        `store_members`, and sets:
        -   `Set-Cookie: __Host-imp_ui_device=<256-bit-token>; HttpOnly; Secure;
            SameSite=Strict; Path=/; Max-Age=2592000`
        -   `Set-Cookie: __Host-imp_ui_session=<256-bit-token>; HttpOnly;
            Secure; SameSite=Strict; Path=/; Max-Age=900` (falling back to
            `imp_ui_device` / `imp_ui_session` with
            `Path=<base_path>; HttpOnly; Secure; SameSite=Strict` only when
            mounted under a non-root `base_path`, since RFC 6265bis restricts
            `__Host-` to `Path=/`). Only domain-separated SHA-256 digests of
            cookies are stored. Every subsequent state-changing request enforces
            `SameSite=Strict` + `check_cookie_csrf` (`Origin` and
            `Sec-Fetch-Site: same-origin`); top-level cross-site links
            (bookmarks or `Open Cloud Workbench ->`) load the unauthenticated
            static HTML shell at `/` first, whose immediate same-origin
            `/api/auth/status` fetch attaches the `SameSite=Strict` cookie
            seamlessly without re-pairing.
    -   **Fail-closed lockout & rate limiting:** Per-IP token bucket enforces at
        most `3` failed pairing attempts per `60 s` (`429 Too Many Requests` +
        `Retry-After: 60`). Globally across all source IPs, after
        `MAX_PAIR_FAILED_ATTEMPTS = 5` invalid submissions against the active
        bootstrap offer, the offer transitions irreversibly to
        `state = "locked_out"` (`fsync`ed), returning `423 Locked`
        (`E_PAIR_LOCKED_OUT`) on all further attempts (even with the original
        token) and emitting a redacted audit record (`source_ip_prefix`,
        `failed_attempts`, `locked_at_ms`, zero token bytes).
    -   **Safe CLI regeneration (expiry or lockout recovery):** `sudo -u imp
        /var/lib/impromptu/slots/current/bin/imp pair --regenerate
        --cloud-bootstrap [--ttl 900] [--add-device]` (runnable with zero SSH
        keys via AWS EC2 Instance Connect, GCP browser serial/IAP console, or
        Azure CLI `az vm run-command invoke`):
        -   Refuses with `E_OWNER_ALREADY_PAIRED` (exit `4`) if an active owner
            device already exists in `devices.db` unless `--add-device` is
            explicitly passed (preventing accidental owner takeover).
        -   Atomically burns any prior `active`/`expired`/`locked_out` bootstrap
            offer, mints a fresh `256-bit`, `15-min` offer (`ttl` clamped to
            `60..=900` seconds for cloud bootstrap), resets `failed_attempts` to
            `0`, and writes the single `https://<host>/?pair=<new-token>` URL to
            `stdout` (`0` bytes logged to `journald` or Store).

```mermaid
stateDiagram-v2
    [*] --> Active: cloud-init mints 256-bit token (TTL=900s, fails=0)
    Active --> Active: bad POST (fails < 5) -> 401 + rate limit
    Active --> Redeemed: valid POST (ct_eq, HTTPS) -> burn + fsync + SameSite=Strict cookie
    Active --> LockedOut: bad POST (fails == 5) -> irreversible burn + 423
    Active --> Expired: now_ms >= expires_at_ms -> 401 E_PAIR_CODE_EXPIRED
    Expired --> Active: local `imp pair --regenerate --cloud-bootstrap`
    LockedOut --> Active: local `imp pair --regenerate --cloud-bootstrap`
    Redeemed --> [*]: owner paired (subsequent devices require Owner auth or `--add-device`)
```

### 3.3 Post-Deploy Mode B -> Mode A Upgrade

Any Mode B instance can join Tailscale later from
`Settings -> Cloud & Migration` (or `imp up --tailscale`) without reinstalling
or migrating; once `https://imp.<tailnet>.ts.net/readyz` returns `200`, the UI
guides closing `80/tcp` and `443/tcp` (or stopping `caddy.service`).

--------------------------------------------------------------------------------

## 4. Zero-SSH In-Browser Provider Auth Wizard

Immediately after claiming owner access (first-run onboarding Step 1, inside the
Cloud Setup Stepper §6.1, and anytime in `Settings -> Providers`), the owner can
authenticate any supported provider directly in the browser with zero SSH.

### 4.1 Supported Providers & Auth-Track Matrix

All providers preserve dual-track `credential_mode`
(`auto | cli_login | api_key`, plus `subscription | enterprise` on `acp`) from
`packages/*/plugin.toml` and install CLI binaries on demand (`DoorClass::OneWay`
confirmation) into `imp`-owned `/var/lib/impromptu/cli-bin/` so the base VM
stays lean.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Provider Tile | Runtime (`HEAD` -> Post-`W5`) | Path A: API Key (`0600` AEAD Vault) | Path B: Device-Code OAuth | Path C: Headless Loopback / OOB Callback Bridge | Persistent Credential Location on VM (`0600` in `0700`) | Live Verify Probe (`setup.verify`) |
|---|---|---|---|---|---|---|
| **Claude** | `packages/claude` (+ `models`) | `ANTHROPIC_API_KEY` | If advertised by CLI version | `claude auth login` (loopback `http://localhost:<port>/callback` or OOB code prompt) | `secrets/secrets.vault` (`plugin:claude`) + `provider-homes/claude/` (`CLAUDE_CONFIG_DIR`) | `claude auth status` (3 s scrubbed PGID) and/or Anthropic `/v1/models` key probe |
| **Codex** | `packages/codex` (+ `models`) | `OPENAI_API_KEY` | `codex login --device-auth` (**default on cloud**) | `codex login` (loopback `http://localhost:1455/auth/callback` fallback) | `secrets/secrets.vault` (`plugin:codex`) + `provider-homes/codex/` (`CODEX_HOME`) | `codex login status` and/or OpenAI `/v1/models` key probe |
| **AGY** | `packages/acp` (`BuiltinPreset::Agy`) | `GEMINI_API_KEY` | If advertised by CLI version | `agy login` (loopback `http://127.0.0.1:<port>/...` callback replay) | `secrets/secrets.vault` (`plugin:acp`) + `provider-homes/agy/` (scoped `XDG_CONFIG_HOME`) | `acp` `agy` auth/initialize probe and/or Gemini API key probe |
| **Gemini** | `packages/gemini` + `packages/acp` (`BuiltinPreset::Gemini`) | `GEMINI_API_KEY` | If advertised by CLI version | `gemini` OAuth login (loopback `http://localhost:<port>/oauth2callback` or OOB code) | `secrets/secrets.vault` (`plugin:gemini` / `plugin:acp`) + `provider-homes/gemini/` | Gemini `/v1beta/models` key probe and/or `gemini --acp` initialize auth probe |
| **OpenCode & Custom ACP** | `packages/acp` (`BuiltinPreset::OpenCode`, `Muse`, custom `profiles.<id>`) | `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `META_API_KEY`, or custom `[[setup.secrets]]` | `opencode auth login` / declared `device_login_cmd` | Declared `login_cmd` with loopback `redirect_uri` or OOB code | `secrets/secrets.vault` (`plugin:acp`) + `provider-homes/<preset>/` | ACP `initialize` + `session/new` dry check / secret probe |
| **Generic Model APIs** | `packages/models` | `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `OPENROUTER_API_KEY`, `XAI_API_KEY`, `DEEPSEEK_API_KEY`, custom HTTPS `base_url` key | N/A | N/A | `secrets/secrets.vault` (`plugin:models` or `global` + `OneWay` grant) | Strict-HTTPS, zero-redirect `SetupValidateSpec` probe (`verify.rs`) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 4.2 Unified Browser Auth State Machine

Extends `packages/services/src/plugin_setup/auth.rs` and
`packages/workbench/ui/provider_onboarding.ts` without breaking any existing
caller:

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Detecting: GET /api/plugins/setup?refresh=1 (setup.list)
    Detecting --> InstallingCli: binary missing + Owner confirms OneWay install
    InstallingCli --> Detecting: installed into /var/lib/impromptu/cli-bin
    Detecting --> AwaitingApiKey: Owner selects Path A (API Key)
    AwaitingApiKey --> Verifying: PUT /api/plugins/{p}/secrets (or setup.secret_set_sealed)
    Detecting --> StartingSession: Owner selects Path B (device_login) or Path C (login)
    StartingSession --> AwaitingDeviceApproval: https verification_url + user_code extracted
    StartingSession --> AwaitingLoopbackCallback: https consent URL + loopback redirect_uri & state bound
    StartingSession --> AwaitingOobCode: https consent URL + declared oob_code prompt
    AwaitingDeviceApproval --> Verifying: CLI exits 0 on poll (setup.auth_status)
    AwaitingLoopbackCallback --> ReplayingCallback: POST /api/plugins/{p}/setup/auth/callback
    ReplayingCallback --> ExchangingTokens: 10-point guard passed -> GET 127.0.0.1:<port><path>
    AwaitingOobCode --> ExchangingTokens: validated single-line code written to child stdin
    ExchangingTokens --> Verifying: CLI finishes token write (0600) & exits 0 (<= 30s)
    Verifying --> Ready: setup.verify == verified (api_ready | cli_ready | both_ready)
    StartingSession --> Failed: spawn/parse error (PGID reaped)
    AwaitingDeviceApproval --> TimedOut: expires_at_ms (default 300s, max 900s; PGID reaped)
    AwaitingLoopbackCallback --> Failed: 3 invalid pastes | OAuth error | TTL (PGID reaped)
    ReplayingCallback --> Failed: SSRF/port/PGID/state mismatch (0 replay, increments fails)
    ExchangingTokens --> Failed: non-zero exit | 30s timeout (PGID reaped)
    Verifying --> Failed: key_rejected | unauthenticated (actionable diagnostic)
    AwaitingDeviceApproval --> Cancelled: setup.auth_cancel (PGID reaped)
    AwaitingLoopbackCallback --> Cancelled: setup.auth_cancel (PGID reaped)
    Failed --> Idle: Retry
    TimedOut --> Idle: Retry
    Cancelled --> Idle: Retry
```

### 4.3 Concrete Contracts for All Three Auth Paths

#### Path A — API Keys (`0600` ChaCha20-Poly1305 AEAD Vault + Live Probe)

1.  **UI:** Masked input (`type="password"`, `autocomplete="off"`,
    `spellcheck="false"`) showing manifest prefix hint (e.g. `sk-ant-...`),
    direct console link, and single **Save & Verify** `<imp-button>`.
2.  **Transport (both standalone and Option B Direct-Store):**
    -   **Host HTTP route `[HEAD]`:** `PUT /api/plugins/{name}/secrets` with
        `{ "key": "<ENV_NAME>", "value": "<secret>", "scope": "plugin" }` over
        HTTPS (`Owner` + CSRF + `Cache-Control: no-store`, `<= 16 KiB`).
    -   **Direct-Store sealed command `[planned]` (`setup.secret_set_sealed`):**
        Removes the `HEAD` Direct-Store limitation in `provider_onboarding.ts`
        without ever placing plaintext secrets in `Store`. On startup,
        `imp agent` mints a volatile in-memory `P-256` ECDH keypair (`Zeroizing`
        private scalar, never persisted to disk, rotated per `boot_id` and every
        `3,600 s`) and commits its public key to `system:host_seal_key` (`{
        key_id, boot_id, alg: "hpke-p256-hkdf-sha256-aes256gcm", public_key_b64,
        expires_at_ms }`, matching lowercase `ENC_ALG_HPKE_P256_AES256GCM` in
        `state/http/src/push.rs`, writable solely by trusted host
        `agent:lead` in `policy:rbac`, readable solely by `Owner`). The browser
        seals `{ plugin, key, scope, value, exp_ms, nonce }` via WebCrypto
        (`crypto.subtle`, matching `ENC_ALG_HPKE_P256_AES256GCM`) with AAD
        `"imp-host-seal-v1\0" || store_uid || "\0" || key_id || "\0" ||
        client_op_id || "\0" || op`. `imp agent` enforces a single-use
        `(key_id, nonce)` replay cache and a strict two-sided freshness window
        `now_ms < exp_ms && exp_ms <= now_ms + 60_000` (rejecting
        already-expired or over-long envelopes with
        `400 E_SEALED_ENVELOPE_EXPIRED`), decrypts into `SecretInput`
        (`Zeroizing` buffer), writes to `SecretStore`, and never echoes the
        value.
3.  **Storage & probe:** On headless Linux cloud VMs (no desktop keychain),
    `SecretStore` (`packages/services/src/secrets.rs`) persists exclusively to
    `/var/lib/impromptu/secrets/secrets.vault` (`0600`, `chacha20poly1305`) +
    `secrets.key` (`0600`, `hkdf-sha256` info `impromptu.secrets.vault.v1`),
    registers the literal with `register_secret_literal` for runtime log
    redaction, injects post-scrub via `ScopedSecretEnv`, and immediately runs
    `POST /api/plugins/{name}/setup/verify` (`{ "target": "secret" }`) returning
    `ProviderVerifyStatus` (`verified` flips the tile green and offers 1-click
    plugin enable).

#### Path B — Device-Code OAuth (`codex login --device-auth` & Device-Auth CLIs)

1.  **Spawn:** `POST /api/plugins/{name}/setup/auth` (or `setup.auth`) with
    `{ "action": "device_login", "confirmed": true, "headless": true }` spawns
    the manifest-declared `device_login_cmd` (zero shell wrappers, verified via
    `verify_auth_binary_identity`) inside a scrubbed `ChildProcessGroup` PGID
    (`scrub_std_child_env` + `EXPLICIT_SCRUB_API_KEY_ENVS`, scoped
    `provider-homes/<provider>` env, `BROWSER=/bin/false`,
    `DEFAULT_AUTH_SESSION_TTL = 300 s`, at most 1 active session per plugin and
    `MAX_CONCURRENT_AUTH_SESSIONS = 8` globally).
2.  **Challenge extraction & UX:** Parses `challenge.verification_url` (enforced
    `is_strict_https_url` + `SENSITIVE_QUERY_KEYS` check) and
    `challenge.user_code` (`^[A-Z0-9]{3,12}(-[A-Z0-9]{3,12})?$`), returning
    `state: "awaiting_user"` with `challenge.callback_mode: "device_code"`. The
    UI renders a single **"Open & Approve"** button (`target="_blank"`,
    `rel="noopener noreferrer"`), a 1-click copyable `user_code` pill, live
    expiry countdown, and **Cancel** button while polling `setup.auth_status`
    every `1.5 s` (backing off to `3 s` after `30 s`).
3.  **Completion:** When the CLI writes its `0600` token under
    `provider-homes/<provider>/` and exits `0`, `imp` normalizes file modes to
    `0600` (rejecting any world/group-readable credential files), automatically
    executes `setup.verify(target: "auth")`, transitions to
    `state: "completed"`, and turns the tile `cli_ready` (or `both_ready`).

#### Path C — Headless Loopback OAuth Callback Bridge (`claude`, `agy`, `gemini`, `opencode`)

Many subscription CLIs (`claude auth login`, `agy login`, `gemini`,
`opencode auth login`) bind an ephemeral `http://127.0.0.1:<port>/<callback>`
listener on the VM and emit an `https://` provider consent URL carrying
`redirect_uri=http%3A%2F%2Flocalhost%3A<port>%2F<path>&state=<csrf_state>` (with
PKCE `code_challenge`). On a remote VM, the user's laptop browser completes
consent and redirects to `http://localhost:<port>/<path>?code=...&state=...`,
which fails to connect on the laptop because the listener lives on the VM.

Impromptu closes that loop with zero SSH, zero port forwarding, zero SSRF, and
zero token logging:

1.  **Wire contract (`[planned]` extensions to `ProviderAuthSessionView`):**

    -   `ProviderAuthSessionState` adds `'awaiting_callback'` and
        `'awaiting_code'`.
    -   `ProviderAuthChallenge` adds:

        ```ts
        export type ProviderAuthCallbackMode = 'device_code' | 'loopback_url' | 'oob_code';
        export interface ProviderAuthChallenge {
          readonly verification_url?: string;
          readonly user_code?: string;
          readonly callback_mode?: ProviderAuthCallbackMode;
          /** Display-only origin hint, e.g. "http://localhost:54545". */
          readonly expected_callback_origin?: string;
          /** Exact bound callback path, e.g. "/callback" or "/oauth2callback". */
          readonly expected_callback_path?: string;
          /** Remaining callback paste attempts before session burn (starts at 3). */
          readonly remaining_attempts?: number;
        }
        ```
    -   Callback submission route:
        `POST /api/plugins/{name}/setup/auth/callback` (`Owner` + CSRF +
        `Cache-Control: no-store`, max body `8 KiB`) and Direct-Store sealed
        counterpart `setup.auth_callback_sealed` (encrypted with
        `system:host_seal_key` so OAuth `code` values NEVER enter `Store`
        plaintext):

        ```json
        {
          "session_id": "auth_01J...",
          "callback_url": "http://localhost:54545/callback?code=...&state=...",
          "confirmed": true
        }
        ```

        (or `{ "session_id": "...", "authorization_code": "...", "confirmed":
        true }` solely when `callback_mode == "oob_code"`).
    -   Response (`200 OK` on completion, `202 Accepted` while CLI finishes
        token exchange, `400`/`403`/`409`/`410`/`423` with typed error code on
        rejection; response body NEVER echoes `callback_url`, `code`, `state`,
        or the CLI listener's HTTP response body).
2.  **Ephemeral session binding at spawn & consent-URL capture:**

    -   At child **spawn** time (before reading stdout/stderr), `auth.rs` sets
        child `stdin` to `ChildStdio::Piped` if and only if `[setup.auth]`
        declares `oob_code_stdin = true` `[planned]` (all other sessions spawn
        with `ChildStdio::Null`).
    -   When `auth.rs` extracts `verification_url` (validated strict
        `https://`), it parses query parameters `redirect_uri` and `state` via
        `reqwest::Url` (already linked in `packages/services/Cargo.toml`; pure
        parsing, zero outbound fetch).
    -   If the raw `redirect_uri` passes pre-parse authority/path validation
        (starts with `http://`, raw host `expected_host` is strictly
        `"localhost"` or `"127.0.0.1"`, explicit canonical decimal `port` in
        `1024..=65535` outside the reserved denylist `5432`, `6543`, `2019`,
        `7700`, `7710`, and all live `imp` triad ports, clean raw path starting
        with `/` with no `..`, `//`, backslashes, `%2f`, or `%2e`, `<= 128`
        ASCII bytes), and non-empty `state` (`16..=512` visible ASCII bytes) is
        present, `auth.rs` closes any unused piped `stdin`, verifies the
        listening socket on `127.0.0.1:<port>` (or dual-stack
        `[::1]`/`[::]:<port>` when a Node/Go CLI binds `localhost` on IPv6) is
        owned by a PID inside the session's `ChildProcessGroup` PGID (Linux
        `/proc/net/tcp` + `/proc/net/tcp6` + `/proc/<pid>/fd` socket-inode
        match, bounded retry `<= 1 s` while CLI binds, recording
        `bound_loopback_ip` as `127.0.0.1` or `::1`; fails closed if owned by
        any other PID/UID), records an in-memory-only `LoopbackCallbackBinding {
        expected_host, bound_loopback_ip, expected_port, expected_path,
        expected_state: SecretInput, child_pgid, redeemed: false,
        failed_attempts: 0, max_attempts: 3 }`, and sets
        `state = "awaiting_callback"`.
    -   If `verification_url` has no loopback `redirect_uri` and the session was
        spawned with `oob_code_stdin = true` (piped `stdin` already open from
        spawn), it enters `state = "awaiting_code"`.
3.  **10-Point Fail-Closed Anti-SSRF & Zero-Log Replay Guard:** Before touching
    any socket on `POST /api/plugins/{name}/setup/auth/callback`:

    1.  **Auth & session state:** Caller is authenticated `Owner` with valid
        same-origin CSRF; `session_id` matches the active non-expired session
        for `{name}` in `state == "awaiting_callback"` with `redeemed == false`
        and `failed_attempts < 3` (else `423 E_CALLBACK_LOCKED`).
    2.  **Byte hygiene:** `callback_url` is `1..=4096` visible ASCII bytes
        (`0x21..=0x7E`), zero control/NUL/whitespace bytes, zero userinfo
        (`username == ""`, `password == None`), and zero `#fragment`
        (`E_CALLBACK_MALFORMED`; implicit-flow fragments are rejected).
    3.  **Raw scheme pin (pre-parse):** Raw `callback_url` starts with exact
        lowercase `"http://"` (`https`, `file`, `data`, `unix`, etc. rejected
        with `E_CALLBACK_SCHEME_DENIED`).
    4.  **Raw literal loopback host pin (strictly BEFORE
        `reqwest::Url::parse`):** Slice the raw authority between `"http://"`
        and the first `'/'` (failing if `'/'` is absent or
        `'@'`/`'?'`/`'#'`/`'\\'` appears in authority), split once on `':'` into
        `(raw_host, raw_port)`, and require
        `raw_host.eq_ignore_ascii_case("localhost") || raw_host == "127.0.0.1"`
        **prior to** WHATWG `reqwest::Url::parse` normalization (which would
        otherwise silently coerce `2130706433`, `0x7f000001`, and `0177.0.0.1`
        into `"127.0.0.1"`). Rejects `0.0.0.0`, `169.254.169.254`, private
        RFC1918 IPs, IPv6/IPv4-mapped literals, octal/hex/decimal integer IPs,
        trailing-dot `localhost.`, and `localhost.<suffix>` with
        `E_CALLBACK_HOST_DENIED`.
    5.  **Raw & parsed exact port pin:** Require `raw_port` to be canonical
        base-10 digits (no leading `'0'`, sign, or whitespace) whose parsed
        `u16` equals `binding.expected_port` and is outside the reserved port
        denylist (`E_CALLBACK_PORT_MISMATCH`).
    6.  **Raw & parsed exact path pin (strictly BEFORE `reqwest::Url::parse`):**
        Inspect the raw path slice from the first `'/'` up to `'?'` (or end of
        string) **before** WHATWG backslash conversion or dot-segment collapse:
        reject any backslash, `"//"`, `"/./"`, `"/../"`, trailing `"/."` or
        `"/.."`, or case-insensitive `"%2f"`, `"%2e"`, `"%5c"`, `"%00"`, require
        `raw_path == binding.expected_path` byte-for-byte, and only then invoke
        `reqwest::Url::parse(callback_url)` asserting
        `url.path() == binding.expected_path` (`E_CALLBACK_PATH_MISMATCH`).
    7.  **Constant-time `state` & query allowlist:** Query contains exactly one
        `state` matching `binding.expected_state` under `subtle::ConstantTimeEq`
        (`E_CALLBACK_STATE_MISMATCH`, defeating login CSRF and cross-session
        replay); every query key is in the closed OAuth callback allowlist
        `{"code", "state", "scope", "iss", "session_state", "authuser",
        "prompt", "hd", "error", "error_description", "error_uri"}` with no
        duplicate `code`, `state`, or `error` (`E_CALLBACK_PARAM_DENIED`). If
        `error` is present (mutually exclusive with `code`, valid `state`
        required), cancel and reap the session cleanly with sanitized `error`
        code and zero loopback replay. Otherwise require non-empty `code`
        (`1..=2048` bytes).
    8.  **Pre-connect PGID socket-owner re-check (anti-TOCTOU):** Re-verify
        immediately before connect that
        `SocketAddr(bound_loopback_ip, expected_port)` is still in `TCP_LISTEN`
        owned by a live PID inside `binding.child_pgid`
        (`E_CALLBACK_LISTENER_GONE`).
    9.  **Zero-DNS, zero-redirect, zero-proxy replay:** Connect directly to
        `SocketAddr::new(binding.bound_loopback_ip, binding.expected_port)`
        (`127.0.0.1` preferred, `[::1]` only if child bound IPv6-only loopback;
        zero hostname lookup) using a dedicated client with
        `redirect::Policy::none()`, `no_proxy()`, `timeout = 5 s`, no cookies,
        sending `GET <expected_path>?<canonical_encoded_query>` with
        `Host: <expected_host>:<expected_port>` (exact `"localhost"` or
        `"127.0.0.1"` recorded from `redirect_uri`) and `Connection: close`;
        drain and discard at most `16 KiB` of response body and never follow
        `3xx` `Location` headers or reflect body/headers to the caller.
    10. **Atomic single-use burn & zeroization:** Flip `binding.redeemed = true`
        before connect; on any failed check 2-8, increment `failed_attempts` and
        if `failed_attempts >= 3` burn the session and kill `child_pgid`; wrap
        `callback_url`, `code`, and `expected_state` in `SecretInput`
        (`Zeroizing` buffers); NEVER log or store any part of `callback_url` or
        query parameters. Wait up to `30 s` (capped by `expires_at_ms`) for the
        CLI to exit `0`, enforce `0600` on written credential files, and run
        `setup.verify(target: "auth")`.

    **Out-of-band code fallback (`oob_code`):** Accept strictly one submission
    matching `^[A-Za-z0-9._~+/=#:-]{8,1024}$` (zero CR/LF/control bytes), write
    `"{authorization_code}\n"` once to child `stdin`, close `stdin`, zeroize the
    buffer, burn the single-use flag, and wait `<= 30 s` for exit `0`.
4.  **Browser UX:** Renders Step 1 **"Open `<Provider>` Sign-In"** button, a
    one-sentence helper (*"After approving, your browser will redirect to a
    `localhost` page that won't connect — copy that full address bar URL and
    paste it below"*), Step 2 masked paste box with instant client-side origin
    sanity hint (*"Matches `localhost:54545/callback`"* — never rejecting valid
    `127.0.0.1` equivalent, auto-submitting or 1-click **Complete Sign-In**),
    and immediate green **Verified** tile upon completion.
5.  **Provider terms notice:** Provider tiles include a concise footnote noting
    that CLI subscription OAuth runs the provider's unmodified official CLI on
    the user's own single-tenant VM and users should adhere to each provider's
    subscription vs. metered API terms (with Path A API keys always one click
    away alongside CLI login).

### 4.4 Credential Persistence Across Restarts, Self-Updates & Migrations

-   **Restarts & self-updates:** Both `secrets/secrets.vault` + `secrets.key`
    and `provider-homes/*` live on `/var/lib/impromptu` (`0700` dirs, `0600`
    files) outside `slots/*` and outside PostgreSQL; VM reboots,
    `imp upgrade`, and `imp upgrade --rollback` preserve all credentials
    untouched.
-   **Migrations (`imp state migrate`):** Credentials are **never** stored in
    `Store` and **never** copied implicitly by `imp state mirror`.
    `imp state migrate --cutover` enforces an explicit three-mode policy:
    1.  `--secrets=skip` (**default**): Zero secret bytes leave the source;
        `CutoverReport.pending_secrets` lists only `{ scope, key, provider }`
        identifiers (plus `pending_provider_logins: ["claude", ...]`) so the
        target UI highlights which tiles to re-authenticate.
    2.  `--secrets=transfer` (**explicit opt-in**, `DoorClass::OneWay` + owner
        confirmation, filterable via `--secret-keys <K1,K2>` and
        `--include-provider-auth <claude,codex,agy,gemini>`): Fetches the
        target's authenticated `system:host_seal_key` over HTTPS (pinned to the
        target's verified `instance_id`), packs each selected `SecretStore` slot
        and each selected `provider-homes/<p>` credential bundle (regular `0600`
        files only, zero symlinks/sockets/traversal, `<= 256 KiB` per provider,
        excluding caches/logs/history) into an `ENC_ALG_HPKE_P256_AES256GCM`
        sealed envelope, installs atomically at `0600` on the target, runs
        `setup.verify` on each transferred provider, and never deletes source
        credentials.
    3.  `--redact-secrets` (on `imp state mirror`): Scrubs incidental secret
        patterns from mirrored `Store` nodes/events/tables via
        `impromptu_core::redact` (reusing `MirrorOptions.redact_secrets` and its
        watermark mode fence in `state/postgres/src/mirror.rs`). A
        redacted mirror is non-lossless and is hard-blocked from `--cutover`
        (`E_REDACTED_MIRROR_NO_CUTOVER`).

--------------------------------------------------------------------------------

## 5. Trivial Upgrades & Zero-Downtime `imp state mirror` -> `imp state migrate --cutover`

### 5.1 Endpoint Addressing & Zero-`argv` Credential Contract

Both `imp state mirror` and `imp state migrate` (subcommands under
`EngineCommand::State` in `imp/src/cli/state.rs` and
`imp/src/state_migrate.rs`) accept any combination of `StoreBackend`
endpoints:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| URI Scheme | Example (Password-Free in `argv`) | Credential Source (`0600` File or Env — NEVER `argv`) | Supported Role |
|---|---|---|---|
| `sqlite://<path>` (or bare file path) | `sqlite://$XDG_STATE_HOME/impromptu/store.db` | Local filesystem permissions (`0600`) | `--from`, `--to` (incl. rollback) |
| `postgres://<user>@<host>:<port>/<db>` | `postgres://impromptu@127.0.0.1:5432/impromptu` or `postgres://impromptu@db.xyz.rds.amazonaws.com:5432/impromptu?sslmode=verify-full` | `--from-env-file` / `--to-env-file` (`0600`) or `IMP_MIRROR_FROM_URL` / `IMP_MIRROR_TO_URL` (reusing `load_strict_postgres_env_file`) | `--from`, `--to` (local PG, RDS, Flexible Server, Neon, Supabase) |
| `https://<imp-host>[:<port>][/stores/<id>]` | `https://imp.tailnet.ts.net` or `https://203-0-113-10.sslip.io` | `--from-env-file` / `--to-env-file` (`IMP_MIRROR_{FROM,TO}_TOKEN`) or bound target slot in `SecretStore` (over `HttpStoreBackend` + Owner Bearer token; `http://127.0.0.1:<port>` permitted in loopback/tests only) | `--from`, `--to` (laptop -> cloud, cloud -> bigger VM, AWS <-> GCP <-> Azure) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Passing any URI with embedded `:password@`, `?token=`, or `?password=` in
`--from`, `--to`, or `--direct-url` exits `2` (`E_SECRET_IN_ARGV`, reusing
`validate_argv_url_no_password` in `state/postgres/src/mirror.rs`)
before opening any connection. Supported migration topologies with one unified
engine: `local SQLite -> cloud PG`,
`local PG -> free RDS / Azure Flexible / Neon / Supabase`,
`free-tier 1 GiB VM -> larger VM`, `AWS <-> GCP <-> Azure`, and
`cloud PG -> local SQLite / local PG`.

### 5.2 `imp state mirror` CLI & Streaming Replication Contract

```text
imp state mirror \
  --from <SRC_URI> \
  --to <DST_URI> \
  [--from-env-file <PATH>] [--to-env-file <PATH>] \
  [--scope <SCOPE>] [--schema <PG_SCHEMA>] \
  [--include-blobs | --no-blobs]          # default: --include-blobs (lossless)
  [--redact-secrets]                      # default: false (blocks --cutover if true)
  [--batch-size <1..=5000>]               # default: 500 (DEFAULT_MIRROR_BATCH_SIZE)
  [--follow | --once]                     # default: --follow (snapshot + live tail)
  [--poll-ms <100..=60000>]               # default: 500 (fallback when SSE/LISTEN idle)
  [--mirror-id <SLUG>]                    # default: deterministic hash of (from, to, scope)
  [--dry-run] [--json]

imp state mirror --status [--mirror-id <SLUG>] [--verify-digest] [--json]
imp state mirror --stop   [--mirror-id <SLUG>] [--json]
```

#### Two-Phase Streaming Replication (1 GiB RAM Safe)

1.  **Phase 1 — Bounded Initial Snapshot (`phase = "snapshotting"`):**
    -   Reads `StoreExportManifest` from `--from` (`store/export`) while
        `--from` stays 100% live and writable. Records snapshot anchor
        `anchor_seq = manifest.sync_meta.head_seq` and validates target
        emptiness or matching `MirrorWatermark` (`__mirror__:<scope>` in
        `store_meta`): if target holds data from a **different**
        `source_store_uid` or changed `redact_secrets` / `include_blobs` flag,
        aborts fail-closed (`E_MIRROR_TARGET_CONFLICT`) unless `--reset-target`
        (`DoorClass::OneWay`) is confirmed.
    -   Streams cursor-paginated pages (`batch_size = 500`, soft transaction cap
        `8 MiB`, `<= 32,760` PostgreSQL bind parameters, peak worker RSS
        `<= 48 MiB`) in deterministic order: (a) dynamic `store_tables` schemas
        & PK-keyset rows, (b) `nodes` (active **and** `deleted = true`
        tombstones, including all `policy:*` nodes, immutable `ac.protocol`
        snapshots, `ac.move` history, `turn_checkpoint:*`, and `queued_input`
        nodes), (c) `node_tag_index` entries
        (`tag, node_id, source, created_at`), (d) `edges`
        (`src, dst, kind, created_at`), (e) `blobs` (chunked streaming copy
        verifying `SHA-256(data) == blob.sha256` on every blob), (f) retained
        `events` (`[events_floor_seq + 1 ..= anchor_seq]`, preserving `seq`,
        `client_op_id`, `events_floor_seq`, `head_seq`, and `after_cursor`), and
        (g) active `op_dedupe` fences (so `DoorClass::OneWay` idempotency
        survives cutover).
    -   Advances `MirrorWatermark` v2 atomically per committed batch so crashes
        or transient network drops resume idempotently without re-copying
        completed ranges. Target records `replica_mode = "read_only"` inside
        `store_meta` under the isolated `__mirror__:<scope>` namespace
        (`MIRROR_META_PREFIX` in `mirror.rs`, keeping tenant `nodes` and parity
        digests 100% untouched while rejecting non-mirror client writes with
        `409 E_MIRROR_TARGET_READ_ONLY` until cutover clears `replica_mode`).
2.  **Phase 2 — Continuous `seq` Delta Tail
    (`phase = "tailing" | "caught_up"`):**
    -   Subscribes to `--from`'s live event stream (PostgreSQL
        `LISTEN impromptu_store_events`, `HttpEventStream` SSE with
        `Last-Event-ID`, or local Store watcher, with `poll_ms` catch-up
        fallback) and applies committed deltas
        `seq > watermark.mirror_events_seq` in causal batches, re-reconciling
        touched nodes/tags/edges/tables/blobs (falling back to a streaming
        keyset merge-join if `source.events_floor_seq` compacted past
        `watermark.mirror_events_seq` or `> 5,000` distinct PKs changed,
        matching `MAX_TRACKED_TOUCHED_PKS` in `mirror.rs`).
    -   When `lag_events == 0`, computes a streaming canonical parity digest
        (§5.3) and enters `phase = "caught_up"`, continuing to tail new commits
        and writing progress strictly out-of-band to
        `/var/lib/impromptu/run/mirror_state.json` (`0600`, atomic `rename(2)`)
        and ephemeral (non-`seq`, non-persisted) SSE `state_mirror_progress`
        frames — **never** committing mirror-status nodes into the source Store,
        so `source.head_seq` is never self-bumped,
        `parity.verified_at_seq == source.head_seq` stays stable while idle, and
        `cutover_eligible` converges deterministically to `true`.

### 5.3 `imp state mirror --status` & Canonical SHA-256 Parity Digest (`imp-state-parity-v1`)

#### Canonical Parity Digest Algorithm (`core::state::parity` `[planned]`)

To guarantee byte-identical parity across heterogeneous backends (SQLite TEXT
JSON vs. PostgreSQL `JSONB`, different physical row orders, compacted event
logs) in `O(1)` memory, both source and target stream records through seven
independent domain-separated SHA-256 hashers using RFC 8785 JSON
Canonicalization Scheme (JCS — lexicographic UTF-16 key sorting, no
insignificant whitespace, canonical number formatting where `-0.0` -> `0`,
integral numbers like `1.0` -> `1`, exact 64-bit `i64`/`u64` integers serialize
as full base-10 digits without IEEE-754 truncation across both SQLite JSON and
PostgreSQL `JSONB`, and canonical UTF-8 string escaping; computed over
post-NUL-sanitization values when `nul_sanitized.total > 0`, with
`nul_sanitized` reported explicitly):

1.  `nodes`: `SHA-256("imp-parity-nodes-v1\0" || for each node ordered by id
    ASC: JCS([id, sorted(tags), owner, body, version, updated_at, deleted]) ||
    "\n")` (includes deleted tombstones).
2.  `node_tags`: `SHA-256("imp-parity-node-tags-v1\0" || for each entry ordered
    by (tag, node_id) ASC: JCS([tag, node_id, source, created_at]) || "\n")`.
3.  `edges`: `SHA-256("imp-parity-edges-v1\0" || for each edge ordered by (src,
    dst, kind) ASC: JCS([src, dst, kind, created_at]) || "\n")`.
4.  `tables`: `SHA-256("imp-parity-tables-v1\0" || for each dynamic table
    ordered by name ASC: JCS([name, canonical_spec]) || "\n" || for each row
    ordered by PK tuple ASC: JCS(canonical_row) || "\n")` (every
    `core::state::SqlVal` cell uses an injective type-tagged tuple across all 7
    variants — `Null -> ["null"]`, `Bool(b) -> ["bool", b]`,
    `Int(i) -> ["int", "<base10_i64>"]`, `Real(f) -> ["real", JCS(f)]` with
    `-0.0 -> 0`, `Text(s) -> ["text", s]`,
    `Blob(bytes) -> ["blob", base64_std(bytes)]`, and
    `Json(v) -> ["json", JCS(v)]` — so `SqlVal::Blob`,
    `SqlVal::Text("b64:...")`, `SqlVal::Int`, `SqlVal::Real`, and `SqlVal::Json`
    can never collide).
5.  `blobs`: `SHA-256("imp-parity-blobs-v1\0" || for each blob ordered by path
    ASC: JCS([path, size_bytes, verified_content_sha256]) || "\n")` (where
    `verified_content_sha256` is computed directly over stored `data` bytes on
    both sides, detecting silent bit-rot).
6.  `policy`: `SHA-256("imp-parity-policy-v1\0" || for each node with id
    starting "policy:" ordered by id ASC: JCS([id, sorted(tags), owner, body,
    version, deleted]) || "\n")` (explicitly pins `policy:rbac`,
    `policy:graph_schema`, `policy:state_machines`, `policy:leases`, and package
    overlay state).
7.  `ac_protocol`: `SHA-256("imp-parity-ac-protocol-v1\0" || for each node
    bearing tag "ac.protocol" ordered by id ASC: JCS([id, sorted(tags), owner,
    body, version, deleted]) || "\n")` (explicitly pins every immutable Agentic
    Calculus protocol snapshot per `INV-AC-03` and `INV-PKG-14`).

The aggregate digest rolls all seven sections in fixed order:

```text
parity_digest = "sha256:" + hex_lower(SHA-256(
  "imp-state-parity-v1\0"
  || nodes || node_tags || edges || tables || blobs || policy || ac_protocol
))
```

#### `imp state mirror --status --json` Wire Schema

```json
{
  "schema_version": 1,
  "mirror_id": "mir_9f3c2a1b",
  "phase": "caught_up",
  "source": { "kind": "sqlite", "uri": "sqlite:///var/lib/impromptu/store.db", "store_uid": "suid_01J...", "head_seq": 48210, "events_floor_seq": 0 },
  "target": { "kind": "postgres", "uri": "postgres://impromptu@db.example:5432/impromptu", "schema": "public", "scope": "default", "head_seq": 48210, "events_floor_seq": 0 },
  "snapshot_progress_pct": 100.0,
  "lag_events": 0,
  "lag_ms": 0,
  "bytes_synced": 184549376,
  "include_blobs": true,
  "redact_secrets": false,
  "cutover_eligible": true,
  "counts": {
    "active_nodes": 12480,
    "deleted_nodes": 312,
    "node_tag_entries": 29104,
    "edges": 18920,
    "tables": 6,
    "table_rows": 4215,
    "blobs": 94,
    "policy_nodes": 5,
    "ac_protocol_nodes": 7
  },
  "nul_sanitized": { "nodes": 0, "node_tag_entries": 0, "edges": 0, "events": 0, "table_rows": 0, "total": 0 },
  "parity": {
    "algorithm": "imp-state-parity-v1",
    "verified_at_seq": 48210,
    "verified_at_ms": 1798416000000,
    "source_digest": "sha256:6b86b273ff34fce19d6b804eff5a3f5747ada4eaa22f1d49c01e52ddb7875b4b",
    "target_digest": "sha256:6b86b273ff34fce19d6b804eff5a3f5747ada4eaa22f1d49c01e52ddb7875b4b",
    "match": true,
    "mismatch_sections": [],
    "sections": {
      "nodes": "sha256:...",
      "node_tags": "sha256:...",
      "edges": "sha256:...",
      "tables": "sha256:...",
      "blobs": "sha256:...",
      "policy": "sha256:...",
      "ac_protocol": "sha256:..."
    }
  },
  "updated_at_ms": 1798416000120,
  "last_error": null
}
```

Definition of `lag_ms`: `0` when `lag_events == 0`; otherwise
`max(0, now_ms - first_unmirrored_source_event.created_at)`. Definition of
`cutover_eligible`: `phase == "caught_up" && lag_events == 0 && parity.match &&
parity.verified_at_seq == source.head_seq && include_blobs && !redact_secrets &&
last_error.is_none()`.

### 5.4 `imp state migrate --cutover` & `--rollback` CLI and Atomic State Machine

```text
imp state migrate --cutover \
  [--mirror-id <SLUG> | --from <SRC_URI> --to <DST_URI>] \
  [--from-env-file <PATH>] [--to-env-file <PATH>] \
  [--backup-dir <PATH>]                   # default: <state_dir>/backups/cutover-<run_id> (0700)
  [--drain-timeout-secs <5..=60>]         # default: 15 (matches self-update-and-hot-reload.md §6.3)
  [--max-preflight-lag-events <0..=1000>] # default: 100
  [--secrets <skip|transfer>]             # default: skip
  [--secret-keys <K1,K2,...>]             # optional subset when --secrets=transfer
  [--include-provider-auth <P1,P2,...>]   # optional CLI OAuth subset (claude,codex,agy,gemini,opencode)
  [--dry-run] [-y | --yes] [--json]

imp state migrate --rollback \
  [--manifest <PATH>]                     # default: latest active cutover manifest
  [--mode <auto|source-resume|freeze-reverse|snapshot>]  # default: auto
  [-y | --yes] [--json]
```

#### Eight-Step Atomic Cutover Sequence

1.  **`Preflight`:** Require `Owner` + `DoorClass::OneWay` confirmation (`--yes`
    or TTY confirm on CLI; `<imp-confirm-gate>` + `approval_ref` bound by
    `params_sha256` to `(mirror_id, target_uri, secrets_mode)` in UI). Acquire
    `lease:system:state_migrate` (mutually exclusive with
    `lease:system:self_update`; returns `409 E_MIGRATION_IN_PROGRESS` on
    conflict). Assert `!redact_secrets`, `include_blobs`,
    `lag_events <= max_preflight_lag_events`, target reachability
    (`/readyz == 200` and compatible `POSTGRES_SCHEMA_VERSION` /
    `DISCOVERY_PROTOCOL_VERSION`), and create `0700` `backup_dir` with `0600`
    `config.toml.bak`, `0600` `postgres.env.bak` (whenever a source
    `postgres.env` exists), and initial `0600` `manifest.json`
    (`phase: "preflight"`, zero embedded credentials). Migration step progress
    streams strictly out-of-band via `0600` `run/migration_state.json` and
    ephemeral non-`seq` SSE `state_migration_progress` events (never mutating
    `source.head_seq`). If `--dry-run`, emit the full `MigratePlanReport` and
    exit `0` with zero state changes.
2.  **`MaintenanceDrain` (reuses
    [`self-update-and-hot-reload.md`](./self-update-and-hot-reload.md) §6.3):**
    Commit `system:maintenance` (`{ mode: "draining", reason: "state_migrate",
    run_id, target_uri_redacted, started_at_ms }`) on source. Source rejects new
    interactive turn starts with `503 Service Unavailable`, `Retry-After: 5`,
    and `X-Imp-Maintenance: draining`. Active `imp agent` turns cooperatively
    drain within `drain_timeout_secs` (`15 s`): `Safe` tools cancel/finish,
    `OneWay`/`Unsafe` tools get `10 s` grace to record `tool_completed` +
    `op_dedupe` (or leave `tool_intent` open for fail-closed
    `E_EXECUTION_UNKNOWN`), turns park with `TurnPhase::Parked`,
    `park_reason: "state_migrate_drain"`, `clean_shutdown: true`
    (`crash_restarts` unchanged), turn leases release, and `queued_input` nodes
    remain `status:queued`.
3.  **`SourceReadOnlyFence` & Verified Snapshot Backup:** Commit
    `system:maintenance` (`mode: "read_only_fenced"`, `run_id`) and atomically
    engage the out-of-band source write fence
    (`fence_state = "read_only_fenced"` under `__mirror__:<scope>`): **all**
    client, agent, and `Owner`/admin Store commits are rejected with
    `503 E_STORE_READ_ONLY_FENCED` (only the migration coordinator holding
    active `lease:system:state_migrate` may later lift the fence on
    abort/rollback or replay verified `freeze-reverse` batches), while reads and
    `store/export` stay 100% open. Record immutable
    `fence_seq = source.head_seq()` and capture a verified pre-cutover snapshot
    into `0700` `backup_dir` at exact `fence_seq` (WAL-safe `store.db.bak` +
    `blobs.bak/` for SQLite, or locked verified `pg_dump` via in-process
    `imp state backup` -> `impromptu_postgres_store::run_backup` for PostgreSQL,
    recording its SHA-256 in `manifest.json` so `--mode=snapshot` is always
    self-contained).
4.  **`FinalDeltaDrain`:** Run a synchronous mirror flush from
    `watermark.mirror_events_seq` through `fence_seq` (capturing all final
    `turn_checkpoint`, `op_dedupe`, `queued_input`, blob, and
    `system:maintenance` commits). Assert `lag_events == 0` and
    `target.head_seq() == fence_seq`.
5.  **`ParityAssert`:** Compute the full 7-section streaming
    `imp-state-parity-v1` SHA-256 digest on both source and target at
    `fence_seq`. If `source_digest != target_digest` or any section disagrees,
    **abort immediately** (`E_PARITY_MISMATCH`, exit `6`), unfence source back
    to `mode: "live"`, resume parked turns on source, and keep target fenced.
6.  **`OptionalSealedSecretSync`:** When `--secrets=transfer`, seal and deliver
    only the confirmed secret slots / provider OAuth bundles (§4.4) and run
    target `setup.verify`. On any transfer or verification failure, abort
    fail-closed and unfence source (zero partial cutover).
7.  **`AtomicPromoteAndFlip`:** Write `manifest.json` (`phase: "flipping"`,
    `fence_seq`, `parity_digest`, `source_uri_redacted`, `target_uri_redacted`,
    `fsync`):
    -   *Backend swap (same host, e.g. SQLite or local PG -> RDS / Flexible /
        external PG):* Preserving `0600` `postgres.env.bak` and
        `config.toml.bak` in `backup_dir`, atomically install `0600` target
        `postgres.env` and updated `config.toml` (stripping stale `store_path`
        keys per `render_postgres_cutover_config`), restart
        `imp state -> imp ui -> imp agent`, verify `GET /readyz == 200` with
        `store_ok: true`, matching `store_uid`, and
        `target.head_seq() == fence_seq` **before** opening writes, then clear
        `__mirror__:<scope>` `replica_mode`, commit
        `system:maintenance.mode = "live"` (recording
        `promoted_seq = target.head_seq() == fence_seq + 1` in `manifest.json`
        with `fsync`), and confirm live `imp agent` heartbeat.
    -   *Instance swap (cross-VM / laptop -> cloud / cross-cloud):* First verify
        target `GET /readyz == 200` (`store_ok: true`, matching `store_uid`,
        `target.head_seq() == fence_seq`) and active target `imp agent`
        reachability while target is still protected by
        `replica_mode = "read_only"`; only after both checks pass, clear
        `__mirror__:<scope>` `replica_mode` on target, commit target
        `system:maintenance.mode = "live"` (recording
        `promoted_seq = target.head_seq() == fence_seq + 1` in `manifest.json`
        with `fsync`), re-confirm target `GET /readyz == 200` + agent heartbeat,
        update local/client active target binding in `config.toml`, and emit
        ephemeral SSE `store_migrated`
        (`{ run_id, target_url, fence_seq, promoted_seq, parity_digest }`) on
        source while keeping source strictly `read_only_fenced` (with
        `X-Imp-Migrated-To: <target_url>` header on write rejections).
    -   Target `imp agent` automatically rehydrates all `TurnPhase::Parked`
        turns and drains preserved `queued_input` nodes in causal order.
8.  **`Committed` (or Lossless Auto-Rollback on Step 2–7 Failure):** Update
    `manifest.json` to `phase: "committed"` with `promoted_seq` (`fsync`). If
    any failure occurs **before** target promotion (`promoted_seq` unset), the
    coordinator automatically restores `config.toml.bak` (and `0600`
    `postgres.env.bak` when present), keeps target `replica_mode = "read_only"`,
    clears source `fence_state`, commits source
    `system:maintenance.mode = "live"`, and resumes source turns (`exit 5` drain
    timeout, `exit 6` parity mismatch, `exit 7` target `/readyz` failure). If a
    post-promotion check fails (`promoted_seq` already set), the coordinator
    first engages target's out-of-band `__mirror__:<scope>`
    `fence_state = "read_only_fenced"` (non-`head_seq`-bumping) and reverts
    blindly **only** when `target.head_seq() == promoted_seq`; if any
    post-promotion commit landed (`target.head_seq() > promoted_seq`), it
    executes lossless `freeze-reverse` before restoring source (or fails closed
    keeping target as the sole writable store if target became unreachable —
    **never** silently discarding committed post-promotion writes).

#### One-Command `--rollback` Modes

Source remains intact and `read_only_fenced` (zero split-brain writes) until the
owner explicitly retires it:

-   `--mode=auto` (default): Atomically engages target's out-of-band
    `__mirror__:<scope>` `fence_state = "read_only_fenced"` (without bumping
    `target.head_seq`), then selects `source-resume` if
    `target.head_seq() == manifest.promoted_seq` (zero post-promotion writes on
    target), else lifts the temporary probe `fence_state` so active turns can
    commit clean `TurnPhase::Parked` checkpoints during `maintenance_drain` and
    executes `freeze-reverse` (re-fencing at `rollback_fence_seq`).
-   `--mode=source-resume` (`< 2 s`): Atomically engages target's out-of-band
    `__mirror__:<scope>` `fence_state = "read_only_fenced"` (zero `head_seq`
    increment) and asserts `target.head_seq() == manifest.promoted_seq`
    (aborting fail-closed with `E_TARGET_ADVANCED_USE_FREEZE_REVERSE` and
    lifting the temporary target fence if any post-promotion commit won the
    race); once verified, commits target
    `system:maintenance.mode = "read_only_fenced"`, restores `config.toml.bak`
    (and `0600` `postgres.env.bak` when present), clears source `fence_state`
    and sets source `system:maintenance` to `mode: "live"`, verifies source
    `/readyz == 200`, and resumes operations with zero data movement.
-   `--mode=freeze-reverse` (lossless post-cutover rollback): Runs steps 2–5 in
    reverse — `maintenance_drain` + out-of-band & `system:maintenance`
    `read_only_fenced` on target at `rollback_fence_seq`, streams
    `[manifest.fence_seq + 1 ..= rollback_fence_seq]` back from target into
    source under the coordinator's `lease:system:state_migrate` capability
    (works for `PG -> PG`, `PG -> SQLite`, and `https -> local/https`), asserts
    full 7-section `imp-state-parity-v1` digest equality at
    `rollback_fence_seq`, restores `config.toml.bak` (and `0600`
    `postgres.env.bak` when present), clears source `fence_state` and promotes
    source to `mode: "live"`, verifies source `/readyz == 200`, and leaves
    target `read_only_fenced`.
-   `--mode=snapshot`: Emergency offline restore from the Step 3
    SHA-256-verified `store.db.bak` (+ `blobs.bak/`) or `imp state backup`
    `pg_dump` artifact in `backup_dir` (plus `config.toml.bak` and
    `postgres.env.bak`) when target is permanently unreachable (explicitly warns
    that post-cutover writes after `fence_seq` are not included).

Exit codes: `0` success, `2` usage / secret-in-`argv`, `3` preflight /
unreachable endpoint, `4` auth / `OneWay` approval rejected, `5` drain timeout
(source restored), `6` parity digest mismatch (source restored), `7` post-flip
`/readyz` failure (auto-rolled back to source).

### 5.5 In-Place Cloud Self-Update & Additive `N <-> N+1` PostgreSQL Migrations

1.  **1 GiB Cloud Release-Binary Self-Update Profile:** Extends
    [`self-update-and-hot-reload.md`](./self-update-and-hot-reload.md) §3–§6
    with default cloud `[upgrade]` config written by `cloud-init`:

    ```toml
    [upgrade]
    mode = "release_artifact"
    channel = "stable"
    release_base_url = "https://github.com/danielsuo/impromptu/releases"
    signing_pubkey_path = "/etc/impromptu/release-signing-key.pub"
    allow_source_build = false   # hard-rejects --repo / cargo build on 1 GiB VMs
    allow_remote = true          # gated strictly on Owner + OneWay + approval_ref
    retain_slots = 3             # strictly current, lkg, lkg.prev (protects 30 GiB disk)
    max_staging_disk_mb = 512
    pre_migrate_backup = true    # runs locked in-process `imp state backup` before DDL bump
    ```

    Staging streams download + SHA-256 + gunzip + tar extraction in `<= 64 MiB`
    RSS, verifies Ed25519 `SHA256SUMS.sig` + SHA-256 + archive safety
    (`INV-UPD-06`), runs candidate `--version` + ephemeral
    `--skip-canary-http=false` smoke, executes `maintenance_drain` -> atomic
    `slots/current` `rename(2)` (rotating `lkg` and `lkg.prev`) ->
    dependency-ordered restart -> `GET /readyz == 200` + `30 s` soak, and
    auto-rolls back to `slots/lkg` on any failure while pruning retired slots
    exceeding `retain_slots = 3`.
2.  **Strictly Additive `N <-> N+1` PostgreSQL Schema Contract:**

    -   Every migration `v_{k}` added to `build_migrations`
        (`state/postgres/src/schema.rs`) MUST be idempotent,
        advisory-locked (`pg_advisory_xact_lock`), and strictly **expand-only**
        relative to release `N`: permitted operations are
        `CREATE TABLE IF NOT EXISTS`, `ALTER TABLE ... ADD COLUMN IF NOT EXISTS`
        (nullable or with a constant non-volatile `DEFAULT` — instant
        catalog-only operation in PostgreSQL 16, zero full-table rewrite lock),
        `CREATE INDEX IF NOT EXISTS` (or non-transactional
        `CREATE INDEX CONCURRENTLY IF NOT EXISTS` on existing large tables), and
        new `store_meta` keys.
    -   Forbidden in a single release hop `N -> N+1`: `DROP TABLE`,
        `DROP COLUMN`, `RENAME TABLE/COLUMN`, narrowing column types, adding
        `NOT NULL` without a server-side `DEFAULT`, or tightening `CHECK` /
        `UNIQUE` constraints that reject valid version-`N` writes. Column/table
        retirement uses a two-release expand-migrate-contract cycle (`>= N+2`)
        that advances `store_meta['min_reader_schema_version']` (default `1`).
    -   Version-`N` binaries query explicit column lists (never positional
        `SELECT *`), tolerate `store_migrations.MAX(version) > N.schema_version`
        whenever `min_reader_schema_version <= N.schema_version` (failing closed
        with `E_SCHEMA_TOO_NEW` only when
        `min_reader_schema_version > N.schema_version`), and automatically run
        in-process `imp state backup` (`[planned]`, calling
        `impromptu_postgres_store::run_backup` inside the single packaged
        `bin/imp` executable) before applying any new migration during
        `imp upgrade`. Consequently, an automatic LKG rollback from `N+1`
        back to `N` — or live `imp state mirror` from an `N` source into an
        `N+1` target — succeeds with zero downtime and zero lost post-upgrade
        rows.

--------------------------------------------------------------------------------

## 6. Workbench & Demo UI Integration

Cloud setup, provider auth, live mirroring, cutover, and rollback are
first-class surfaces in Impromptu's UI (`packages/workbench/ui/` ->
`packages/workbench/ui/`), built strictly on `@imp/components`
([`visual-style.md`](./visual-style.md)) and `@imp/core/commands`
(`INV-PKG-16`).

### 6.1 Top-Level Welcome & Demo Entry Point ("Try Demo" vs. "Set up on Cloud")

First-time visitors — whether landing on the zero-backend static demo bundle
(backed by deterministic `demo.sqlite` with `demoMode: true`), a freshly started
unconfigured local `imp`, or a disconnected web/mobile shell — MUST NOT have to
hunt through `Settings` to discover 1-click cloud setup:

1.  **Welcome Choice Surface:** Renders a calm, two-action header card directly
    on the welcome / empty-state landing view:
    -   **`Try Demo`** (secondary/primary-equal `<imp-button>`): Opens the live
        interactive Workbench immediately over a disposable copy of
        `demo.sqlite` (zero account, zero network latency) and pins a quiet,
        non-blocking topbar pill: **`Demo · Set up on Cloud (Free Tier) ->`**
        (plus a `Reset Demo` menu item). Clicking the pill opens the Cloud Setup
        Drawer at any moment without losing the user's place.
    -   **`Set up on Cloud (Free Tier)`** (primary `<imp-button>`): Opens the
        4-step **Cloud Setup `<imp-drawer>`** (`<= 250 ms` transition, zero
        blocking modals, keyboard-navigable, works identically from static demo
        mode and live local `imp`):
        -   **Step 1 — Choose Free-Tier Cloud & Launch:** Three side-by-side
            cards (**AWS Free Tier** [`12 mo free`], **GCP Always-Free**
            [`Always Free · 1 GB/mo egress`], **Azure Free Tier**
            [`12 mo free`]) rendered from embedded
            `tools/deploy/cloud/manifest.json`.
            Each card exposes: (a) **PostgreSQL** `<imp-select>`
            (`Local tuned PG 16 (1 GiB)` vs. `Free-Tier RDS PG 16` on AWS /
            `External Postgres URL` on GCP / `Free-Tier Flexible PG 16` on
            Azure), (b) **Connection** toggle
            (`Tailscale · 0 public ports (recommended)` with a 1-click
            `Generate Tailscale auth key ->` link and copy reminder vs.
            `One-time pairing link · no extra account`), (c) region
            `<imp-select>` constrained to free-tier-eligible regions, (d)
            collapsible 2-line eligibility & `$1` budget-alert summary, and (e)
            script-first deploy actions (**Deploy via script with `@lead`** and
            **Copy deploy script**) emitting the exact parameterized
            `tools/deploy/cloud/launch.sh` command (zero browser console
            redirects). **Security rule:** No secret (`TailscaleAuthKey`,
            external `DATABASE_URL`, DB password, or pairing token) is **ever**
            interpolated into the script command `argv` or saved to
            `localStorage`; sensitive values are supplied via a `0600`/`0400`
            file, environment variable, or silent `/dev/tty` prompt.
        -   **Step 2 — Connect Your Instance (Zero SSH):** Single input
            accepting either `https://imp.<tailnet>.ts.net` (Mode A) or the
            `https://<host>/?pair=<token>` pairing link from the cloud Outputs
            tab (Mode B). Displays an elapsed readiness indicator polling
            `GET /readyz` and `GET /.well-known/impromptu` (`HelloResponse` v2)
            with clean phase copy (*"Waiting for TLS & PostgreSQL..."* ->
            *"Instance ready"*), then claims the owner session (in local `imp`,
            probes server-side via `cloud.target_probe` and binds via
            `cloud.target_connect`; in static demo mode, `GET /readyz` and
            `GET /.well-known/impromptu` emit credential-free
            `Access-Control-Allow-Origin: *` headers and demo CSP allows
            `connect-src 'self' https:` for `credentials: 'omit'` readiness
            checks, falling back to direct new-tab navigation when private
            tailnet CORS/PNA blocks cross-origin reads, then hands off directly
            to the newly deployed cloud origin at Step 3 so pairing cookies stay
            strictly same-origin on the cloud domain).
        -   **Step 3 — Authenticate Providers:** Renders the unified `Claude`,
            `Codex`, `AGY`, `Gemini`, and `+ More Providers` tiles supporting
            Path A (API Key), Path B (Device-Code **"Open & Approve"**), and
            Path C (Loopback Callback 1-paste bridge) inline with live green
            **Verified** badges (plus a *Skip for now* link and, when migrating
            from a configured local `imp`, an explicit unchecked `OneWay` toggle
            to transfer selected existing credentials sealed via
            `ENC_ALG_HPKE_P256_AES256GCM`).
        -   **Step 4 — Open Workbench (Optional Local State Migration):** From
            demo or fresh setup, clicks **`Open Cloud Workbench ->`** straight
            into the authenticated composer. From a local `imp` with existing
            state, offers a 1-click **`Mirror & Migrate Local State`** action
            (inline progress bar -> green **SHA-256 Parity Verified** badge ->
            gated **Cutover & Open Cloud Workbench ->**).

### 6.2 `Settings -> Cloud & Migration` & Command Palette

Adds `CLOUD_SECTION_ID = 'cloud'` (`Settings -> Cloud & Migration`,
`packages/workbench/ui/cloud_settings.ts` `[planned]`, Owner-visible; read-only
topology summary for non-Owners) with four focused cards:

1.  **Current Instance & Free-Tier Health:** Shows backend (`SQLite` or
    `PostgreSQL 16` + `local | rds | flexible | external`), cloud/tier badge,
    ingress mode (`Tailscale · 0 open ports` or `Auto-TLS · Paired`), live RAM /
    swap / persistent-disk meters, GCP monthly egress meter (`used / 1,024 MiB`
    with `750 MiB` warning and `900 MiB` conserve toggle), 12-month free-tier
    expiry countdown (when applicable), pending security-reboot indicator, last
    verified `pg_dump` backup timestamp, and shortcut to `Settings -> Updates`
    (release-binary self-update).
2.  **Launch or Connect Target:** Reuses the §6.1 three-cloud free-tier launcher
    cards (plus a *"Connect any existing Impromptu URL or PostgreSQL DSN"* mode
    for upgrading to a bigger VM, managed PG, or another cloud) and the **"Paste
    Pairing Link / Connect Target"** input that verifies `GET /readyz`, pins
    `instance_id`, and stores the paired Bearer credential in local
    `SecretStore` (`0600`).
3.  **Live State Mirror, Cutover & Rollback:**
    -   **Controls:** `Start Live Mirror`, `Verify Parity Now`, and
        `Pause / Stop Mirror`, driven in real time by out-of-band
        `run/mirror_state.json` (`GET /api/state/mirror` /
        `state.mirror_status`) and ephemeral non-`seq` SSE
        `state_mirror_progress` events (zero self-referential `head_seq` bumps).
    -   **Live metrics:** Phase pill (`Snapshotting` / `Tailing` / `Caught up` /
        `Error`), snapshot progress bar (`0-100%`), `lag_events`, `lag_ms`,
        `bytes_synced` (human-formatted + exact count), entity counts, and a
        **`SHA-256 Parity Verified`** `<imp-badge>` (green only when
        `parity.match === true && lag_events === 0`, expandable to show all 7
        section digests and short hash `sha256:6b86b273...`; amber while
        `lag_events > 0`; red with `mismatch_sections` on mismatch).
    -   **Explicit credential transfer option (default off):** Unchecked
        checkbox *"Transfer selected provider credentials (end-to-end
        encrypted)"* revealing per-secret and per-provider-CLI checkboxes (zero
        secret values ever displayed).
    -   **Gated `Cutover to Target` button:** Disabled (`aria-disabled="true"`
        with inline reason tooltip, e.g. *"Waiting for lag to reach 0 and
        SHA-256 parity match"*) unless `status.cutover_eligible === true`. On
        click, fetches `state.migrate_plan` (dry-run summary) and opens host
        `<imp-confirm-gate>` (`DoorClass::OneWay`) detailing source -> target,
        exact `head_seq`, `parity_digest`, active turns to park/resume,
        estimated drain (`<= 15 s`), selected secret mode, and read-only source
        retention. During execution, streams the 8 cutover steps live via
        out-of-band `run/migration_state.json` + ephemeral non-`seq` SSE
        `state_migration_progress` frames (keeping `fence_seq` immutable).
    -   **Post-cutover & 1-click Rollback:** Displays a prominent
        **`Open Cloud Workbench ->`** link plus a persistent
        **`Rollback to Previous Instance`** `<imp-button>` (showing whether
        `source-resume` [`0` new writes, `< 2 s`] or lossless `freeze-reverse`
        [`K` new events mirrored back with parity check] will run, gated by
        `<imp-confirm-gate>`). If the user opens the old read-only instance, a
        top `<imp-callout>` displays *"This instance was migrated to
        `<target_url>` and is read-only"* with **`Open Active Instance ->`** and
        **`Roll Back Here`**.
4.  **Provider Authentication & Paired Devices:** Embeds quick-status chips for
    `Claude`, `Codex`, `AGY`, `Gemini`, and generic providers (jumping straight
    to the §4 auth drawer) and links to `Settings -> Paired Devices` for device
    revocation and Tailscale status.

**Command Palette (`omnibox.ts`, `Cmd+Shift+P` / `Ctrl+Shift+P`):** Registers
`Cloud: Set Up on Cloud (AWS / GCP / Azure Free Tier)`,
`Cloud: Connect Cloud Target`, `Cloud: Start Live State Mirror`,
`Cloud: Verify State Parity (SHA-256)`, `Cloud: Cutover to Mirrored Target`,
`Cloud: Roll Back State Migration`, and `Cloud: Authenticate Provider`.

### 6.3 UI Host Commands, HTTP Routes & Store Status Nodes (`[planned]`)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Operation (`agent_command` `op`) | HTTP Equivalent (Host Router) | Min `DoorClass` & Auth | Purpose & Secret Hygiene |
|---|---|---|---|
| `cloud.launch_catalog` | `GET /api/cloud/catalog` (also bundled statically for demo mode) | `Read` (public in demo, authed in live) | Returns validated `tools/deploy/cloud/manifest.json` (pinned release tag, 3-cloud SKU/region/PG options, URL templates) |
| `cloud.health` | `GET /api/cloud/health` (projects `system:cloud_health`) | `Read` (`Owner` for full metrics) | RAM, swap/zram, disk, PG mode/pool, ingress mode, monthly egress meter, free-tier expiry, last backup, reboot flag |
| `cloud.target_probe` | `POST /api/cloud/targets/probe` | `Read` (`Owner`) | Strict-HTTPS SSRF-guarded probe of target `/readyz` + `/.well-known/impromptu` (blocks RFC1918/link-local/IMDS except Tailscale CGNAT `100.64.0.0/10` & ULA `fd7a:115c:a1e0::/48`) |
| `cloud.target_connect` | `POST /api/cloud/targets/connect` | `TwoWay` (`Owner`) | Redeems HPKE-sealed pairing link/token against target, pins `instance_id` + `store_uid`, saves Bearer token in `SecretStore` |
| `state.mirror_start` | `POST /api/state/mirror` | `OneWay` (`Owner` + `approval_ref`) | Starts/resumes streaming mirror worker; updates out-of-band `0600` `run/mirror_state.json` + ephemeral non-`seq` SSE `state_mirror_progress` (URI-redacted, zero credentials, zero `head_seq` bump) |
| `state.mirror_status` | `GET /api/state/mirror` | `Read` (`Owner`) | Returns §5.3 JSON status (`lag_events`, `lag_ms`, `bytes_synced`, `parity`); optional `verify_digest: true` |
| `state.mirror_stop` | `POST /api/state/mirror/stop` | `TwoWay` (`Owner`) | Gracefully stops live tail while preserving target `MirrorWatermark` for idempotent resume |
| `state.migrate_plan` | `POST /api/state/migrate/plan` | `Read` (`Owner`) | Dry-run preflight summary (eligibility, `head_seq`, `parity_digest`, active turn count, pending secrets, rollback mode) |
| `state.migrate_cutover` | `POST /api/state/migrate/cutover` | `OneWay` (`Owner` + `approval_ref` bound to `params_sha256`) | Executes §5.4 8-step atomic cutover; streams progress via out-of-band `0600` `run/migration_state.json` + ephemeral non-`seq` SSE `state_migration_progress` (`GET /api/state/migrate`) |
| `state.migrate_rollback` | `POST /api/state/migrate/rollback` | `OneWay` (`Owner` + `approval_ref` bound to `params_sha256`) | Executes `auto` / `source-resume` / `freeze-reverse` / `snapshot` rollback from verified `CutoverManifest` |
| `setup.secret_set_sealed` | `PUT /api/plugins/{name}/secrets` `[HEAD]` | `TwoWay` (`Owner`) | Saves API key to `0600` `SecretStore` via volatile `system:host_seal_key` HPKE envelope (zero plaintext in `Store`) |
| `setup.auth_callback_sealed` | `POST /api/plugins/{name}/setup/auth/callback` | `TwoWay` (`Owner`) | Delivers loopback OAuth callback URL or OOB code to §4.3 10-point validator (zero plaintext in `Store` or logs) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 7. Anti-Staleness & Continuous Verification Architecture

Cloud 1-click templates and CLI OAuth bridges rot silently unless every moving
boundary is continuously exercised: cloud providers deprecate VM images and
shift free-tier SKUs, internal CLI flags/config keys drift from `cloud-init`,
binary growth erodes a `1 GiB` RAM budget, and upstream provider CLIs (`claude`,
`codex`, `agy`, `gemini`) rename login flags or change callback URL formats.
Impromptu prevents staleness with a **three-tier automated verification
ladder**.

### 7.1 Tier 1 — Per-Commit Hermetic CI (`0` Cloud Credentials, Blocking Every PR/Commit)

Runs deterministically offline with zero cloud accounts and zero paid API calls,
wired into `tools/verify/doctor.sh --strict`, `tools/verify/test.sh`, and
`.github/workflows/ci.yml`:

1.  **Three-Cloud Template, `cloud-init` & Shell Static Validation
    (`tools/verify/verify_cloud_templates.sh` `[planned]`, target `< 10 s`):**
    -   `python3 tools/deploy/cloud/render.py --check`: asserts rendered
        artifacts and
        embedded `cloud-init` hashes are byte-for-byte up to date and
        reproducible.
    -   **AWS:** `cfn-lint --strict` (plus pure-Python structural policy check
        when `cfn-lint` is absent) on `tools/deploy/cloud/aws/cloudformation.yaml`
        verifying valid intrinsic functions, SSM Ubuntu 24.04 parameter refs,
        IMDSv2 `HttpTokens: required`, `0` ingress rules in `UseTailscale`,
        strictly `[80, 443]` in `UsePairing`, `0` `22/tcp`, RDS
        `PubliclyAccessible: false`, no `MaxAllocatedStorage`, `MultiAZ: false`,
        `NoEcho: true` on all secrets, and zero banned billable resource types
        (`AWS::EC2::NatGateway`, `AWS::ElasticLoadBalancingV2::*`,
        `AWS::SecretsManager::Secret`, `AWS::KMS::Key`).
    -   **GCP:** `terraform fmt -check` + `terraform validate` (with
        `-backend=false`) + HCL policy check on `tools/deploy/cloud/gcp/*.tf`
        asserting `e2-micro`, `pd-standard`, `<= 30 GiB`,
        `{us-west1, us-central1, us-east1}` region validation, `ubuntu-2404-lts`
        image family, `0` ingress in `tailscale`, strictly `80,443` in
        `pairing`, `0` `tcp:22`, `sensitive = true` on secrets, and
        `shellcheck -S warning` on `launch.sh`.
    -   **Azure:** `az bicep build` byte-for-byte parity check against
        `tools/deploy/cloud/azure/azuredeploy.json` + ARM
        schema/policy check asserting `Standard_B1s` default, `Premium_LRS`
        (tier `P6`) `<= 64 GiB` (rejecting billable `StandardSSD_LRS` `E6`),
        Flexible Server `Standard_B1ms <= 32 GiB` with `autoGrow: 'Disabled'`
        and `highAvailability.mode: 'Disabled'`, `securestring` on secrets, `0`
        `22/tcp`, zero Bastion/NAT/LB resources.
    -   **`cloud-init` & scripts:** `cloud-init schema --config-file` across all
        rendered
        `(aws|gcp|azure) x (local|managed|external) x (tailscale|pairing)`
        matrix combinations, `shellcheck -S warning` on every extracted shell
        block, `systemd` unit directive lint, and
        `tools/verify/pre_push_audit.sh`
        (`0` internal leaks, `0` secrets).
2.  **Template-vs-Binary & Template-vs-UI Drift Gate
    (`imp/tests/cloud_contract_drift_test.rs` + `doctor.sh`
    `cloud-template-parity` `[planned]`, `< 5 s`):**
    -   Extracts every `imp` CLI invocation (including
        `imp state {backup,mirror,migrate}`, `imp pair`, `imp up`, and
        `imp upgrade`) from `cloud-init.yaml.tmpl`, `systemd/*.service`, and
        `launch.sh`, and parses each through `AgentCli::try_parse_from` (fails
        immediately if any flag or subcommand is renamed or removed).
    -   Deserializes every rendered `config.toml` variant through the real
        strict (`deny_unknown_fields`) `[store]`, `[store.postgres]`,
        `[store.http]`, `[ui]`, and `[upgrade]` parsers, and validates rendered
        `postgres.env` through `load_strict_postgres_env_file`.
    -   Asserts `postgresql-1gib.conf` invariants (`shared_buffers == 128MB`,
        `work_mem == 4MB`, `maintenance_work_mem == 32MB`,
        `max_connections == 20 >= config.store.postgres.max_connections + 4`,
        `listen_addresses == '127.0.0.1'`,
        `password_encryption == 'scram-sha-256'`).
    -   Asserts `/readyz`, `/.well-known/impromptu`, and `/api/auth/pair/web`
        paths and response schemas match live `store_http` / `ui` routes.
    -   Asserts 1:1 parameter bijection between
        `tools/deploy/cloud/manifest.json`
        (consumed by Workbench UI launcher) and `cloudformation.yaml`
        `Parameters`, `gcp/variables.tf`, and `azure/main.bicep` `param`s, plus
        exact release archive naming parity with `.github/workflows/release.yml`
        and zero secret parameters in generated launch URLs.
3.  **Hermetic 1 GiB RAM E2E Harness (`tools/verify/verify_cloud_1gib_e2e.sh`
    `[planned]`, `< 90 s`):**
    -   Boots an offline Linux container / `systemd-run` cgroup v2 scope capped
        at `memory.max = 1073741824` (`1 GiB`) and
        `memory.swap.max = 2147483648` (`2 GiB`).
    -   Executes the rendered bootstrap against a local mock HTTPS release
        server: verifies tampered `SHA256SUMS.sig` aborts fail-closed, then
        installs valid signed release, starts PostgreSQL 16 with
        `postgresql-1gib.conf` and `imp up --supervised`, verifies
        `GET /readyz == 200`, `memory.events` `oom_kill == 0`, combined idle RSS
        `<= 600 MiB`, peak load RSS `<= 850 MiB`, and `imp` UID `!= 0` with
        strict `0600`/`0700` modes on `config/`, `auth/`, `secrets/`, and
        `provider-homes/`.
    -   Exercises Mode B pairing (single-use burn,
        `SameSite=Strict; Secure; HttpOnly`, `GET` non-burn, concurrent race,
        TTL expiry, 5-attempt lockout, `imp pair --regenerate`), Mode A mock
        `tailscaled` claim & Funnel `403`, all three §4 provider auth tracks
        against local mock OAuth/API servers (including full 10-point SSRF
        rejection corpus and zero-token log scan), full `imp state mirror`
        (SQLite -> PG and PG -> PG) -> 7-section `imp-state-parity-v1` check
        (plus 1-byte tamper rejection) -> `imp state migrate --cutover` (with
        live parked turn + `queued_input` + source read-only fence) ->
        `imp state migrate --rollback` (`source-resume` and `freeze-reverse`),
        additive `N -> N+1 -> N` PG migration + release-binary self-update +
        auto-LKG rollback, and Workbench unit + headless Chromium CDP tests
        covering Welcome `"Try Demo"` / `"Set up on Cloud (Free Tier)"` and
        `Settings -> Cloud & Migration`.

### 7.2 Tier 2 — Scheduled Live Cloud Free-Tier Canaries (`.github/workflows/cloud-canary.yml` `[planned]`)

Runs **weekly** (`cron: '17 6 * * 1'`), as a **pre-release gate** before cutting
stable tags in `release.yml`, and on `workflow_dispatch` against dedicated,
isolated AWS, GCP, and Azure canary accounts authenticated exclusively via
short-lived GitHub Actions **OIDC workload identity federation** (zero static
cloud keys):

1.  **Matrix:** `aws-local-pg` (`t3.micro`, Mode A & Mode B), `aws-rds-pg`
    (`t3.micro` + `db.t4g.micro`, Mode A), `gcp-local-pg` (`e2-micro` in
    `us-west1`, `pd-standard` 30 GiB, Mode A & Mode B), `azure-local-pg`
    (`Standard_B1s`, Mode A & Mode B), and `azure-flexible-pg` (`Standard_B1s` +
    `Standard_B1ms`, Mode A).
2.  **End-to-End Live Probe (`timeout-minutes: 35` per leg):**
    -   Pre-check live image resolution, free-tier SKU availability in target
        region, and cloud pricing/SKU metadata (catches deprecated images,
        retired `B1s`/`t3.micro`/`e2-micro` SKUs, or changed free-tier defaults
        before provisioning).
    -   Deploy the **exact** published 1-click template tagged
        `imp-canary=true`, `imp-canary-run=<run_id>`, and
        `imp-canary-expires-epoch=<now+3600>`.
    -   Poll `GET /readyz == 200` (`<= 300 s` local PG, `<= 720 s` managed PG)
        with valid publicly trusted TLS certificate (zero `--insecure` bypass).
    -   Run external TCP port scan from runner: assert `0` open ports in Mode A
        and strictly `{80, 443}` in Mode B (`22` and `5432` closed/filtered).
    -   In Mode B, redeem the real one-time pairing link and assert
        `SameSite=Strict; Secure; HttpOnly` cookie + replay `401`. In Mode A,
        connect the runner via an ephemeral tagged tailnet client, first assert
        that an unauthenticated tagged-peer owner claim is rejected with
        `403 E_TAILSCALE_HUMAN_REQUIRED` (`INV-CLOUD-04`), and then claim an
        owner session by redeeming a one-time bootstrap pairing token minted via
        the cloud provider's IAM-authenticated run-command
        (`imp pair --regenerate --cloud-bootstrap`, plus user-identity
        `TailscaleOwnerLogin` smoke when configured). Check `/api/cloud/health`
        (PostgreSQL `16`, `shared_buffers == 128MB`, `2 GiB` swap + `zram`
        active, `0` OOM kills, GCP egress `< 50 MiB`), commit/read nodes +
        edges + table rows + blob + `policy:*` + `ac.protocol`, and execute live
        `imp state mirror` -> `parity.match == true` ->
        `imp state migrate --cutover` -> `imp state migrate --rollback`.
3.  **Unconditional Teardown, Orphan Sweeper & `$0` Budget Guardrails:**
    -   An `if: always()` teardown step destroys the stack / Terraform state /
        resource group (with `RetainStorageOnDelete=false` in canary runs only)
        and asserts `0` surviving VMs, disks, snapshots, DB instances, IPs,
        VPCs, SSM parameters, or tailnet ephemeral nodes.
    -   An independent 6-hourly **orphan-resource sweeper** job scans all three
        canary accounts, force-deletes any resource with
        `imp-canary-expires-epoch < now`, and fails if any untagged billable
        resource exists. Each canary account carries a hard `$1.00/mo` billing
        alarm (and `$0.01` forecasted anomaly alert); aggregate runtime is
        `< 2 hours/month` per cloud — strictly `$0.00/mo` inside free-tier
        allowances.
    -   Any failure blocks stable release promotion and opens or updates a
        deduplicated `cloud-canary` GitHub Issue with redacted logs identifying
        the exact cloud, template leg, and failing assertion.

### 7.3 Tier 3 — Provider CLI Auth Contract Smoke (`.github/workflows/provider-auth-canary.yml` `[planned]`)

Prevents upstream CLI updates from silently breaking Path B or Path C in the
browser wizard:

1.  **Per-commit pinned fixture suite
    (`packages/services/tests/provider_auth_contract_test.rs` `[planned]`):**
    Replays version-tagged stdout/stderr + loopback-socket golden fixtures for
    `claude`, `codex`, `agy`, `gemini`, and `opencode` (including ANSI escapes,
    wrapped URLs, device codes, loopback `redirect_uri` + PKCE `state`, OOB code
    prompts, and error banners) and enforces `last_verified` manifest freshness
    (`ProviderFreshnessStatus` in `provider_onboarding.ts`).
2.  **Weekly + pre-release live CLI canary:** Inside an isolated, egress-audited
    container (`1 GiB` RAM cap), installs the latest published releases of
    `claude`, `codex`, `agy` (when publicly downloadable), `gemini`, and
    `opencode`, and asserts for each:
    -   `<bin> --version` matches `plugin.toml` `version_regex` and satisfies
        `min_version`.
    -   Declared `login_cmd`, `device_login_cmd`, `logout_cmd`, and status probe
        flags (`claude auth login`, `claude auth status`,
        `codex login --device-auth`, `codex login status`, `agy login`,
        `gemini`, `opencode auth login`) are accepted (no unknown-flag exit
        `2`).
    -   Dry-starting `device_login_cmd` / `login_cmd` under the real
        `plugin_setup/auth.rs` headless executor produces a valid
        `state == "awaiting_user"` (with strict-`https://` `verification_url` +
        `user_code`) or `state == "awaiting_callback"` / `"awaiting_code"` (with
        verified child-PGID loopback socket + non-empty `state`) within `15 s`,
        and `setup.auth_cancel` reaps the entire PGID within `2 s` (zero
        interactive human login required).
    -   Updates `tools/deploy/cloud/provider-cli-lock.json` on green or files a
        deduplicated `provider-auth-drift` GitHub Issue with sanitized diff on
        any flag, banner, or callback contract change.

--------------------------------------------------------------------------------

## 8. Formal Invariants & Symmetric Adversarial Test Oracles

Every invariant `INV-CLOUD-01..16` maps 1:1 to an executable adversarial test
oracle `T-CLOUD-01..16` (`INV-CLOUD-01..12` cover core free-tier deploy,
PostgreSQL, zero-SSH security, browser provider auth, mirror/cutover/rollback,
and in-place upgrades; `INV-CLOUD-13..14` cover UI integration and package
boundaries; `INV-CLOUD-15..16` cover anti-staleness verification).

### 8.1 Formal Invariants (`INV-CLOUD-01` .. `INV-CLOUD-16`)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| ID | Invariant | Enforcement Boundary | Oracle |
|---|---|---|---|
| `INV-CLOUD-01` | **1 GiB RAM & zero-compile survival:** Shared `cloud-init` provisions `256 MiB` `zram` + `2 GiB` `0600` swapfile, tuned PG 16 (`shared_buffers=128MB`, `work_mem=4MB`, `maintenance_work_mem=32MB`, `max_connections=20`), non-root `imp` user, hardened `systemd` unit, `unattended-upgrades`, and persistent `/var/lib/impromptu`, NEVER executes on-box `cargo`/`rustc`/frontend builds, keeps idle RSS `<= 600 MiB`, and sustains `0` OOM kills on PG or `imp state` under concurrent turn + mirror load. | `tools/deploy/cloud/{cloud-init.yaml.tmpl,postgresql-1gib.conf,systemd/impromptu.service}` | `T-CLOUD-01` |
| `INV-CLOUD-02` | **Signed release-artifact integrity:** Both `cloud-init` initial install and `imp upgrade` verify Ed25519 `SHA256SUMS.sig` against pinned `release-signing-key.pub` AND exact `SHA256SUMS` archive digest over TLS 1.2+ and reject symlinks/traversal/setuid entries fail-closed before unpacking or mutating `slots/current`. | `cloud-init.yaml.tmpl`, `imp/src/supervise`, `.github/workflows/release.yml` | `T-CLOUD-02` |
| `INV-CLOUD-03` | **Free-tier SKU, firewall & zero-surprise-bill guardrails:** AWS (`t3.micro`/`t2.micro` + local PG or free `db.t4g.micro`/`db.t3.micro` `20 GiB` private RDS), GCP (`e2-micro` + `30 GiB` `pd-standard` in `us-west1`/`us-central1`/`us-east1` + local/external PG + `1 GB/mo` egress meter/conserve guard), and Azure (`Standard_B1s` + `64 GiB` tier `P6` `Premium_LRS` + local PG or free `Standard_B1ms` `32 GiB` Flexible PG) provision zero banned billable resources, disable DB storage autogrow, expose `0` inbound ports in Mode A and strictly `80/443` in Mode B (`0` `22/tcp`, `0` public `5432/tcp`), enforce IMDS + Azure WireServer (`168.63.129.16`) non-root block while preserving `systemd-resolve` (`:53`) and `systemd-timesync`/`_chrony` (`:123`), and wire optional `$1/mo` budget alerts. | `tools/deploy/cloud/{aws,gcp,azure}/*`, `impromptu-health.timer` | `T-CLOUD-03` |
| `INV-CLOUD-04` | **Mode A Tailscale zero-port & `SO_PEERCRED` Unix-socket identity isolation:** `TailscaleAuthKey` never enters `argv` or persistent disk, `imp` binds strictly to `127.0.0.1` + `0600` `TailscaleServeUnixListener`, `Tailscale-Funnel-Request` is always rejected (`403`), Tailscale identity is trusted strictly over `SO_PEERCRED`-verified `TailscaleServeUnixListener` (`peer_cred.uid == expected_daemon_uid` + live `query_tailscaled_whois`, NEVER over TCP `127.0.0.1`), spoofed `Tailscale-User-*` headers from local TCP or non-daemon Unix peers are stripped/rejected, tagged non-human peers cannot claim owner, `TailscaleOwnerLogin` (when set) restricts owner claim strictly to that login, and single-winner CAS prevents second-user owner takeover. | `cloud-init.yaml.tmpl`, `state/http/src/tailscale.rs` | `T-CLOUD-04` |
| `INV-CLOUD-05` | **Mode B one-time pairing token security:** Bootstrap tokens have `256` bits CSPRNG entropy, persist strictly as domain-separated SHA-256 digests in `0600` `auth/devices.db` (outside all Store trees), expire at `900 s` (`15 min`), never burn on `GET`/`HEAD`, compare in constant time (`subtle::ConstantTimeEq`) over HTTPS only, burn atomically on first valid `POST` issuing `HttpOnly; Secure; SameSite=Strict` cookies (`__Host-` at `/`), lock out irreversibly after `5` failed attempts, and require local `imp pair --regenerate --cloud-bootstrap` (which refuses takeover once an owner exists without `--add-device`). | `state/http/src/{auth,device_auth,device_auth_handlers}.rs`, `imp/src/cli/pair.rs`, `Caddyfile.tmpl` | `T-CLOUD-05` |
| `INV-CLOUD-06` | **Zero-SSH API-key & device-code auth hygiene (Paths A & B):** API keys write strictly to `0600` ChaCha20-Poly1305 `secrets.vault` (directly over HTTPS or via single-use volatile `P-256` HPKE `setup.secret_set_sealed` — zero plaintext in `Store`), register for log redaction, and pass live `setup.verify`; device-code sessions run manifest-declared binaries in scrubbed PGIDs (zero ambient API-key leak), surface only strict-`https://` verification URLs + sanitized user codes, and reap all child PIDs on completion/cancel/TTL. | `packages/services/src/{secrets.rs,plugin_setup/{auth,verify}.rs}` | `T-CLOUD-06` |
| `INV-CLOUD-07` | **Zero-SSRF, zero-log headless loopback OAuth callback bridge (Path C):** Callback replay succeeds ONLY for an active `Owner` session when raw pre-`reqwest::Url::parse` inspection confirms lowercase `http://`, literal raw host `localhost` or `127.0.0.1` (blocking integer/hex/octal IP normalization), canonical decimal port matching non-reserved `expected_port` owned at both capture and pre-connect time by a live PID in `child_pgid`, raw path matching `expected_path` (zero backslash/dot-segment/`%2f`/`%2e` tricks), constant-time `state` match, allowlisted query keys, and unspent single-use flag (`< 3` failures); connects directly to `SocketAddr(bound_loopback_ip, expected_port)` with `Host: <expected_host>:<expected_port>`, zero DNS, zero redirects, zero proxy, zero response reflection, and zero `code`/callback-URL bytes in logs, responses, or `Store` (and zero `state` bytes outside the initial `Owner` `challenge.verification_url`). | `packages/services/src/plugin_setup/auth.rs` | `T-CLOUD-07` |
| `INV-CLOUD-08` | **Persistent `0600` credential durability & explicit opt-in migration transfer:** All `secrets/*`, `auth/*`, `config/postgres.env`, and `provider-homes/*` files maintain `0600` inside `0700` dirs on `/var/lib/impromptu`, survive VM reboots and `imp upgrade` and `imp upgrade --rollback`, never appear in `store/export` or `imp state mirror`, default to `--secrets=skip` on `imp state migrate`, require explicit `Owner` `OneWay` confirmation + HPKE sealing for `--secrets=transfer`, and never enter `argv`, `config.toml`, launch URLs, or `CutoverManifest`. | `SecretStore`, `mirror.rs`, `cutover.rs`, `cloud-init.yaml.tmpl` | `T-CLOUD-08` |
| `INV-CLOUD-09` | **Idempotent, lossless universal streaming mirror & parity digest:** `imp state mirror` replicates active + deleted `nodes`, `node_tag_index`, `edges`, `events` (`floor_seq`/`head_seq`/`after_cursor`), dynamic `store_tables`, SHA-256-verified `blobs`, `policy:*`, `ac.protocol`, and active `op_dedupe` across `sqlite://`, `postgres://`, and `https://` in bounded `<= 48 MiB` RSS, resumes idempotently from fenced `MirrorWatermark` (`source_store_uid`, `redact_secrets`, `include_blobs`), rejects non-mirror writes on replica targets, and produces identical 7-section `imp-state-parity-v1` SHA-256 digests iff state is equal (detecting any 1-bit mutation in any section). | `core/src/state/parity.rs`, `state/postgres/src/{mirror,mirror_tables}.rs`, `imp/src/state_migrate.rs` | `T-CLOUD-09` |
| `INV-CLOUD-10` | **Atomic zero-data-loss cutover & split-brain prevention:** `imp state migrate --cutover` enforces single-flight `lease:system:state_migrate`, emits status strictly out-of-band (`run/{mirror,migration}_state.json` + ephemeral non-`seq` SSE so `head_seq` never self-bumps), backs up `config.toml.bak` + `0600` `postgres.env.bak`, hard-blocks redacted or blob-omitted mirrors, parks in-flight turns via `system:maintenance` (`clean_shutdown: true`, `crash_restarts` unchanged, `queued_input` preserved, `OneWay` tools `op_dedupe`-fenced), write-fences source against all client/agent/admin commits at immutable `fence_seq` with a verified Step 3 snapshot (`store.db.bak` or `imp state backup`), drains to `lag_events == 0`, asserts `source_digest == target_digest` and target `/readyz == 200` before clearing `replica_mode` and promoting (`promoted_seq = fence_seq + 1`), resumes parked turns on target, and keeps source strictly `read_only_fenced`. | `imp/src/state_migrate.rs`, `state/postgres/src/cutover.rs`, `StoreTurnJournal` | `T-CLOUD-10` |
| `INV-CLOUD-11` | **Fail-closed auto-rollback & lossless 1-command `--rollback`:** Any pre-promotion failure (or post-promotion failure when out-of-band fenced `target.head_seq() == promoted_seq`) restores `config.toml.bak` + `0600` `postgres.env.bak` and source `mode: "live"`, while post-promotion failures after `target.head_seq() > promoted_seq` execute `freeze-reverse` or fail closed without ever dropping committed target writes; `imp state migrate --rollback` fences target without bumping `head_seq` and restores source in `< 2 s` via `source-resume` (`head_seq == promoted_seq`), losslessly reverse-mirrors post-`fence_seq` commits with 7-section SHA-256 parity via `freeze-reverse`, or restores the verified Step 3 backup via `snapshot`. | `imp/src/state_migrate.rs`, `state/postgres/src/cutover.rs` | `T-CLOUD-11` |
| `INV-CLOUD-12` | **Zero-compile self-update & `N <-> N+1` additive PostgreSQL rollback safety:** Cloud `[upgrade]` enforces `allow_source_build = false` and `retain_slots <= 3`, takes a verified `pg_dump` backup before any DDL version bump, applies strictly expand-only PG migrations that keep `min_reader_schema_version <= N`, and guarantees `slots/lkg` (version `N`) reads and writes cleanly after an automatic or manual rollback from `N+1` with zero dropped columns or lost rows. | `state/postgres/src/{schema,backup}.rs`, `imp/src/supervise` | `T-CLOUD-12` |
| `INV-CLOUD-13` | **Welcome/Demo & `Settings -> Cloud & Migration` UI safety and gating:** Welcome/demo renders top-level `Try Demo` (isolated `demo.sqlite`, `demoMode: true`) and `Set up on Cloud (Free Tier)` (4-step `<imp-drawer>`); launch URLs are 100% secret-free; `Settings -> Cloud & Migration` streams live `lag_events`/`lag_ms`/`bytes_synced`/parity via SSE, disables `Cutover` unless `cutover_eligible === true`, gates `Cutover`, `Rollback`, and `--secrets=transfer` behind host `<imp-confirm-gate>` (`OneWay` + `params_sha256`-bound `approval_ref`), and preserves a persistent 1-click `Rollback` control; uses strictly `@imp/components` and `@imp/core/commands`. | `packages/workbench/ui/{cloud_launcher,cloud_settings,provider_onboarding,settings,omnibox,shell}.ts` | `T-CLOUD-13` |
| `INV-CLOUD-14` | **Five-directory package & OSS purity (`INV-PKG-01..18`, `INV-TOPO-01`):** `0` I/O in `core/`, `0` sibling package or `impromptu_turn` edges, `0` new external Cargo crates, `0` process spawning in `imp state`, `0` secrets/DB creds in `imp ui`, `0` Rust crates in `tools/deploy/cloud/`, and `0` internal symbols or leaked credentials across `pre_push_audit.sh` and `doctor.sh --strict`. | `tools/verify/{doctor.sh,pre_push_audit.sh}`, `imp/tests/architecture_test.rs` | `T-CLOUD-14` |
| `INV-CLOUD-15` | **Zero template-vs-binary & template-vs-UI drift (Tier 1 anti-staleness):** Every commit validates AWS CloudFormation, GCP Terraform/`launch.sh`, Azure Bicep/ARM (`az bicep build` parity), rendered `cloud-init` schemas, `shellcheck`, every embedded `imp` CLI flag, every rendered `config.toml`/`postgres.env` key, `postgresql-1gib.conf` pool math, `manifest.json` <-> 3-cloud parameter bijection, and `release.yml` artifact naming — failing closed on any drift. | `tools/verify/verify_cloud_templates.sh`, `imp/tests/cloud_contract_drift_test.rs`, `doctor.sh` | `T-CLOUD-15` |
| `INV-CLOUD-16` | **Continuous live-cloud & provider-CLI freshness (Tiers 2 & 3 anti-staleness):** Scheduled weekly and pre-release OIDC live canaries verify real AWS, GCP, and Azure free-tier 1-click templates end-to-end with unconditional `always()` teardown, 6-hourly orphan-resource sweeping (`0` leaked resources), and `$1/mo` budget alarms; pinned + weekly live provider CLI smoke tests verify `claude`, `codex`, `agy`, `gemini`, and `opencode` version/auth/callback contracts and block or alert on upstream drift. | `.github/workflows/{cloud-canary,provider-auth-canary}.yml`, `provider_auth_contract_test.rs` | `T-CLOUD-16` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 8.2 Symmetric Adversarial Test Oracles (`T-CLOUD-01` .. `T-CLOUD-16`)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Oracle | Invariant | Adversarial Setup & Concrete Pass/Fail Assertion |
|---|---|---|
| `T-CLOUD-01` | `INV-CLOUD-01` | Boot rendered bootstrap inside a `1 GiB` `memory.max` + `2 GiB` `memory.swap.max` cgroup v2 container with `cargo`/`rustc`/`gcc` absent (`tools/verify/verify_cloud_1gib_e2e.sh`): verify swap/`zram` unit & script provisioning in unprivileged container dry-run (and assert live `swapon --show` lists `zram0` `256 MiB` prio `100` + `/var/swap/impromptu.swap` `2 GiB` mode `0600` prio `10` on Tier 2 live VMs / privileged microVMs); PG 16 `SHOW` matches `shared_buffers=128MB`, `work_mem=4MB`, `maintenance_work_mem=32MB`, `max_connections=20`, `listen_addresses=127.0.0.1`; `imp` runs as non-root UID with `NoNewPrivileges=1` and `CapEff=0`; `GET /readyz == 200`; combined idle RSS `<= 600 MiB`; then run simultaneous `imp state mirror` (10k nodes + 32 MiB blobs), active mock turn, and a deliberate `450 MiB` transient child allocation -> assert transient child is contained/reaped while `postgresql` and `imp state` retain original PIDs and `0` OOM kills. |
| `T-CLOUD-02` | `INV-CLOUD-02` | Serve four adversarial release bundles from mock HTTPS server: (a) 1-bit flipped `SHA256SUMS.sig`, (b) valid signature over mismatched tarball SHA-256, (c) tarball containing `../etc/cron.d/pwn` and a symlink entry, (d) plain `http://` non-loopback `release_base_url` -> assert both `cloud-init` installer and `imp upgrade` exit non-zero, extract `0` files, and leave `slots/current` untouched; then serve validly signed archive -> assert clean atomic activation. |
| `T-CLOUD-03` | `INV-CLOUD-03` | Evaluate `cloudformation.yaml`, `gcp/*.tf`, and `azure/main.bicep` across all parameter combinations: assert GCP `terraform plan` rejects `region="europe-west1"`, `machine_type="e2-small"`, `boot_disk_type="pd-balanced"`, and `boot_disk_size_gb=50` when `allow_paid_sku=false` and Azure pins `Premium_LRS` (`P6`, `<= 64 GiB`, rejecting billable `StandardSSD_LRS` `E6`); assert AWS/GCP/Azure emit `0` ingress rules in Mode A, strictly `{80,443}` in Mode B, `0` `22/tcp`, `0` public `5432/tcp`, RDS/Flexible autogrow disabled, IMDSv2 required, `imp`-UID TCP/UDP to `169.254.169.254` and Azure WireServer `168.63.129.16:{80,32526}` dropped while `systemd-resolve` `:53` (`getent hosts github.com`) and `systemd-timesync`/`_chrony` `:123` succeed, and `$1.00` budget resource created when `BudgetAlertEmail` is set; feed synthetic NIC counters of `760 MiB` and `920 MiB` into `impromptu-health` on GCP -> assert `warning` `InboxNode` at `760 MiB` and `conserve` pause of background blob sync (while interactive chat succeeds) at `920 MiB`. |
| `T-CLOUD-04` | `INV-CLOUD-04` | Execute Mode A bootstrap with mock `tailscale`: assert `/proc/*/cmdline` and disk/logs contain `0` occurrences of `tskey-auth-` and `/run/impromptu-bootstrap/ts.key` is unlinked; send requests with (a) `Tailscale-Funnel-Request: ?1` -> `403`, (b) forged `Tailscale-User-Login: owner@example.com` both over local TCP `127.0.0.1` from UID `imp` and over `tailscale-store.sock` from a non-root UID -> stripped/rejected (`401`/`403`, `0` owner claim), (c) tagged device identity without human login -> `403 E_TAILSCALE_HUMAN_REQUIRED`, (d) `bob@example.com` when `TailscaleOwnerLogin=alice@example.com` -> `403 E_TAILSCALE_OWNER_MISMATCH`, (e) two concurrent first-claim requests over `SO_PEERCRED`-verified daemon socket from `alice@example.com` and `mallory@example.com` (empty pin) -> strictly one `200` owner claim and one `403`. |
| `T-CLOUD-05` | `INV-CLOUD-05` | Mint Mode B bootstrap token (`43`-char `base64url`, assert `devices.db` mode `0600` contains SHA-256 digest only and `0` raw token bytes): (a) send `GET /?pair=<tok>` and `HEAD /?pair=<tok>` -> assert `Cache-Control: no-store`, `Referrer-Policy: no-referrer`, `0` query bytes in Caddy log, token still `active`; (b) attempt `POST /api/auth/pair/web` over non-TLS -> `400 E_TLS_REQUIRED`; (c) race two concurrent valid HTTPS `POST /api/auth/pair/web` calls -> strictly one `200` returning `Set-Cookie: __Host-imp_ui_session=...; HttpOnly; Secure; SameSite=Strict; Path=/` and one `401 E_PAIR_CODE_USED`; (d) replay valid token -> `401 E_PAIR_CODE_USED`; (e) mint second token, advance clock `+901 s` -> `401 E_PAIR_CODE_EXPIRED`; (f) mint third token, send 5 wrong tokens across rotating IPs -> `423 E_PAIR_LOCKED_OUT`, then submit the real third token -> still `423 E_PAIR_LOCKED_OUT`; (g) run `imp pair --regenerate --cloud-bootstrap` -> new token succeeds; run again after owner paired without `--add-device` -> exits `4` (`E_OWNER_ALREADY_PAIRED`). |
| `T-CLOUD-06` | `INV-CLOUD-06` | (a) Save `ANTHROPIC_API_KEY` via `PUT /api/plugins/claude/secrets` and `OPENAI_API_KEY` via Direct-Store `setup.secret_set_sealed` (with local mock provider `/v1/models`): assert `secrets.vault` and `secrets.key` are `0600`, raw key bytes appear `0` times in `Store` `events`/`nodes`/`store/export` and logs, replaying the same sealed envelope returns `409` replay rejection, submitting an expired (`exp_ms = 0` or `exp_ms == now_ms`) or over-long (`exp_ms = now_ms + 61_000`) envelope or uppercase `alg` returns `400 E_SEALED_ENVELOPE_EXPIRED` / `400`, and `setup.verify` flips tiles to `api_ready`. (b) Start `codex` `device_login` with synthetic `codex` shim that dumps `env` and prints device URL + code `ABCD-1234`: assert `OPENAI_API_KEY`/`ANTHROPIC_API_KEY` are absent from child env, non-HTTPS challenge URLs are dropped, valid URL + code surface in `setup.auth_status`, completion verifies `cli_ready`, and cancelling a second session reaps all grandchild PIDs within `2 s`. |
| `T-CLOUD-07` | `INV-CLOUD-07` | Start Path C loopback auth session whose child binds `127.0.0.1:<P>/callback` with `state=ST_VALID_12345678`, plus a decoy non-child listener on `127.0.0.1:<Q>` and a mock IMDS listener: submit adversarial callbacks (1) `http://169.254.169.254/latest/meta-data/?code=x&state=ST_VALID_12345678`, (2) `https://localhost:<P>/callback?...`, (3) `http://2130706433:<P>/callback?...`, (4) `http://localhost.evil.test:<P>/callback?...`, (5) `http://127.0.0.1:<Q>/callback?...` (wrong port), (6) `http://127.0.0.1:5432/callback?...` (reserved port), (7) `http://localhost:<P>/callback/../admin?...` and `%2e%2e`, (8) wrong `state`, (9) extra `?evil=1` or duplicate `code`, (10) `#access_token=xyz` fragment, (11) unauthenticated / missing-CSRF caller, (12) kill child and re-bind `<P>` from an unrelated PID (TOCTOU) -> assert **zero** TCP connections reach any decoy/IMDS/unrelated socket and 3rd bad attempt locks & reaps the session. On a fresh session, submit valid `http://localhost:<P>/callback?code=SECRET_CODE_99&state=ST_VALID_12345678` where child replies `302 Location: http://169.254.169.254/` -> assert single GET delivered, `302` NOT followed, second replay rejected (`409`), CLI exits `0` -> `cli_ready`, `SECRET_CODE_99` appears `0` times in any log, HTTP response, or Store table, and `ST_VALID_12345678` appears `0` times in any log, callback HTTP response, or Store table (outside the initial `Owner`-only `challenge.verification_url`). |
| `T-CLOUD-08` | `INV-CLOUD-08` | Populate `secrets.vault` and `provider-homes/{claude,codex,agy,gemini}/` (`0600`), restart `impromptu.service`, run `imp upgrade` + `imp upgrade --rollback` -> assert all secrets and CLI sessions remain intact and `0600`. Run `imp state mirror` + `imp state migrate --cutover` (default `--secrets=skip`) -> assert `0` secret/OAuth files transferred and `pending_secrets` lists key names only; attempt `--from postgres://user:pw@host/db` -> exits `2` (`E_SECRET_IN_ARGV`); run `--cutover --secrets=transfer --secret-keys ANTHROPIC_API_KEY --include-provider-auth claude` with a planted symlink inside `provider-homes/claude/` -> assert symlink rejected fail-closed; remove symlink and re-run with `OneWay` approval -> assert only `ANTHROPIC_API_KEY` + `claude` OAuth arrive on target (`0600`, sealed in transit, `0` plaintext in Store/manifest/logs) and `OPENAI_API_KEY` is NOT transferred. |
| `T-CLOUD-09` | `INV-CLOUD-09` | Seed a rich Store (active + deleted tombstone nodes, `node_tag_index` metadata, typed edges, 3 dynamic ORM tables covering all 7 `SqlVal` variants incl. `Blob(b"hi")` vs `Text("b64:aGk=")` vs `Json`, 16 blobs, `policy:*` overlay, immutable `ac.protocol` + `ac.move`, compacted `events_floor_seq > 0`, active `op_dedupe`, and JSON objects with permuted key orders & `1` vs `1.0`). Run `imp state mirror` across `SQLite -> PG`, `PG -> PG`, and `https -> https`, killing the mirror mid-snapshot (`SIGKILL`) and resuming -> assert idempotent completion, peak mirror RSS `<= 48 MiB`, direct client write to target rejected (`409 E_MIRROR_TARGET_READ_ONLY`), and `imp state mirror --status --json` reports `lag_events == 0`, `lag_ms == 0`, `cutover_eligible == true` (zero self-referential `head_seq` bump across repeated polls), accurate `bytes_synced`, and `parity.match == true`. Then independently flip 1 byte in each of the 7 sections on target (`nodes`, `node_tags`, `edges`, `tables` incl. swapping `Blob(b"hi")` for `Text("b64:aGk=")`, `blobs`, `policy`, `ac_protocol`) -> assert `parity.match == false` and `mismatch_sections` names the exact tampered section every time. |
| `T-CLOUD-10` | `INV-CLOUD-10` | With a live mirror active, start an agent turn running a `OneWay` tool (with `op_dedupe` key) + a queued `queued_input`, plus continuous background writes; invoke `imp state migrate --cutover --yes`: assert (a) redacted mirror and `--no-blobs` mirror are rejected pre-drain, (b) concurrent second cutover gets `409 E_MIGRATION_IN_PROGRESS`, (c) live cutover drains & parks turn (`clean_shutdown: true`, `crash_restarts == 0`), fences source at `fence_seq`, flushes final delta to `lag_events == 0`, verifies `source_digest == target_digest`, promotes target, resumes parked turn + `queued_input` on target with `OneWay` tool executed strictly once, and (d) post-cutover writes to source fail `503 E_STORE_READ_ONLY_FENCED` while reads succeed. |
| `T-CLOUD-11` | `INV-CLOUD-11` | (a) Inject a 1-row target mutation immediately before `ParityAssert` -> assert cutover exits `6` (`E_PARITY_MISMATCH`) and auto-unfences source to `mode: "live"` with parked turns resumed. (b) Inject target `/readyz == 503` before `replica_mode` clear -> assert cutover exits `7`, target never promoted, and `config.toml.bak` + `0600` `postgres.env.bak` + source `mode: "live"` restored; inject a post-promotion failure after 1 target commit (`head_seq == promoted_seq + 1`) -> assert blind revert is refused and commit is preserved (`freeze-reverse` or fail-closed target-live). (c) Complete valid cutover and immediately run `imp state migrate --rollback --yes` -> assert non-bumping fence confirms `target.head_seq() == promoted_seq` and `source-resume` completes in `< 2 s` (restoring `postgres.env.bak`). (d) Complete valid cutover, commit 50 new nodes + 2 blobs + 1 `ac.move` on target, then run `imp state migrate --rollback --yes` -> assert `freeze-reverse` reverse-mirrors all 50+ commits, verifies 7-section SHA-256 parity match, restores source live, and fences target read-only; separately verify `--mode=snapshot` restores the Step 3 `store.db.bak` / `imp state backup` dump cleanly. |
| `T-CLOUD-12` | `INV-CLOUD-12` | Configure cloud `[upgrade]` (`allow_source_build = false`, `retain_slots = 3`): (a) invoke `imp upgrade --repo .` -> rejected (`E_SOURCE_BUILD_DISABLED`); (b) apply 4 sequential release upgrades `v1 -> v2 -> v3 -> v4` -> assert strictly 3 slots (`v4`, `v3`, `v2`) remain on disk; (c) have `v5` apply an additive PG migration (`ADD COLUMN IF NOT EXISTS extra_meta JSONB`, `min_reader_schema_version = 1`), write a node, then fail post-restart soak -> assert verified pre-migrate `pg_dump` exists in `backups/`, supervisor auto-rolls back to `v4` (`slots/lkg`), `v4` reaches `/readyz == 200` and reads/writes all rows including post-`v5` schema without error, and a synthetic `min_reader_schema_version = 99` fails closed with `E_SCHEMA_TOO_NEW`. |
| `T-CLOUD-13` | `INV-CLOUD-13` | Unit + headless Chromium CDP test (`packages/workbench/ui/tests/cloud_*.test.ts`): (a) open Welcome/Demo -> assert `Try Demo` loads seeded `demo.sqlite` with `Demo · Set up on Cloud (Free Tier)` pill and `0` external requests, and `Set up on Cloud (Free Tier)` opens `<imp-drawer>` (`<= 250 ms`, `0` raw `<dialog>`/`<select>`) generating valid AWS/GCP/Azure URLs with `0` secret substrings even when Tailscale mode is selected; (b) open `Settings -> Cloud & Migration` + Command Palette -> connect mock cloud target, start mirror, assert `Cutover` button is disabled while `lag_events == 3` and when `parity.match == false`, becomes enabled only when `lag_events == 0 && parity.match == true`, requires `<imp-confirm-gate>` (`isTrusted`), keeps secret-transfer unchecked by default, renders `Open Cloud Workbench ->` + `Rollback to Previous Instance` after cutover, and rejects non-Owner `state.migrate_cutover` with `403`. |
| `T-CLOUD-14` | `INV-CLOUD-14` | Run `./tools/verify/doctor.sh --strict`, `./tools/verify/pre_push_audit.sh --fast`, `cargo tree --offline -p impromptu_postgres_store -p impromptu_store_http`, and `imp/tests/architecture_test.rs`: assert `0` I/O imports in `core/src/state/parity.rs`, `0` `impromptu_turn` edges on `postgres_store`/`store_http`, `0` new external Cargo crates, `0` `.rs`/`Cargo.toml` in `tools/deploy/cloud/`, `0` child spawns from `imp state`, and `0` OSS leak or secret findings. |
| `T-CLOUD-15` | `INV-CLOUD-15` | Run `tools/verify/verify_cloud_templates.sh` and `imp/tests/cloud_contract_drift_test.rs`, plus mutation self-tests injecting (a) an unknown `--bogus-flag` into `cloud-init.yaml.tmpl`, (b) an unknown `[store.postgres]` key in rendered `config.toml`, (c) `max_connections = 6` in `postgresql-1gib.conf`, (d) a renamed parameter in `manifest.json` missing from `cloudformation.yaml`, and (e) a stale `azuredeploy.json` vs `main.bicep` -> assert clean tree exits `0` and all five injected drifts fail closed with exact file/line diagnostics. |
| `T-CLOUD-16` | `INV-CLOUD-16` | (a) Execute `.github/workflows/cloud-canary.yml` across AWS, GCP, and Azure canary accounts (including a fault-injected mid-run failure leg): assert green legs pass `/readyz`, TLS, external port-scan (`0` ports in Mode A, `{80,443}` in Mode B), pairing, PG 16 tuning, and live mirror/cutover/rollback, the failed leg still executes `always()` teardown leaving `0` resources, and the 6-hourly orphan sweeper deletes a synthetic expired `imp-canary=true` resource. (b) Execute `provider_auth_contract_test.rs` + `.github/workflows/provider-auth-canary.yml`: assert pinned fixtures pass and an injected renamed flag or stale `last_verified` date fails loudly with actionable provider diagnostics. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 9. Disjoint Single-Concern Rollout Waves (`C1`–`C7`)

Implementation splits into seven small, single-concern, strictly file-disjoint
cards arranged in three parallel waves (`C1..C5` deliver the complete CLI/cloud
deploy, zero-SSH pairing, browser auth backend, universal mirror/cutover, and
cloud self-update engine; `C6` delivers Workbench & Demo UI integration; `C7`
locks in the three-tier anti-staleness CI and live canary harness):

```text
Wave 1 (4-way parallel, 0 file overlap):   [C1 Templates]  [C2 Pairing/TS]  [C3 Auth Bridge]  [C4 Mirror/Migrate]
                                                 \               |                 |                 /
Wave 2 (2-way parallel, 0 file overlap):          +-------- [C5 Cloud Upgrade & Health] ------------+
                                                  +-------- [C6 Workbench & Demo Cloud UI] ---------+
                                                                         |
Wave 3 (continuous ratchet lock-in):                [C7 3-Tier Anti-Staleness CI & Canaries]
```

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Card | Single Concern | Exclusive File Slice (`0%` Overlap Across Parallel Cards) | Depends On | Invariants & Oracles Closed |
|---|---|---|---|---|
| **`C1`** | Shared `1 GiB` hardened `cloud-init`, tuned PG 16 drop-in, `systemd`/Caddy units, Ed25519 `SHA256SUMS.sig` release signing, `manifest.json`, and script-based AWS CloudFormation, GCP Terraform, & Azure Bicep/ARM templates + `launch.sh` scripts (plus honest free-tier/budget docs in `tools/deploy/cloud/README.md`) | `tools/deploy/cloud/**`, `.github/workflows/release.yml` | None | `INV-CLOUD-01`, `INV-CLOUD-02` (bootstrap), `INV-CLOUD-03` (`T-CLOUD-01..03`) |
| **`C2`** | Zero-SSH connection & pairing security: Mode A Tailscale first-owner CAS claim (`TailscaleOwnerLogin`, human-only check, Funnel `403`) + Mode B `256-bit` `15-min` single-use bootstrap token, `HttpOnly; Secure; SameSite=Strict` (`__Host-`) cookies, `GET` non-burn + instant URL strip, 5-attempt global lockout, and `imp pair --regenerate --cloud-bootstrap` | `state/http/src/{auth,device_auth,device_auth_handlers,tailscale}.rs`, `state/http/tests/cloud_pairing_test.rs`, `imp/src/cli/pair.rs` *(post-`W5`: `state/http/**`, `imp/src/cli/pair.rs`)* | None | `INV-CLOUD-04`, `INV-CLOUD-05` (`T-CLOUD-04`, `T-CLOUD-05`) |
| **`C3`** | Headless in-browser provider auth backend: Path C 10-point raw pre-`reqwest::Url::parse` zero-SSRF PGID+port+state-pinned loopback OAuth callback bridge + spawn-piped OOB code bridge, volatile `P-256` HPKE `system:host_seal_key` (`hpke-p256-hkdf-sha256-aes256gcm`) for Direct-Store `setup.{secret_set_sealed,auth_callback_sealed}`, `0600` `provider-homes/*` scoping, and `claude`/`codex`/`gemini`/`acp` (`agy`, `gemini`, `opencode`) `[setup.auth]` metadata | `packages/services/Cargo.toml` *(workspace `p256`, `aes-gcm`, `subtle`; `0` new external crates)*, `packages/services/src/{plugin_setup/auth.rs,secrets.rs}`, `packages/services/tests/loopback_oauth_bridge_test.rs`, `clients/web/src/{api.rs,plugin_setup_rpc.rs}`, `packages/{claude,codex,gemini,acp}/plugin.toml` | None | `INV-CLOUD-06`, `INV-CLOUD-07`, `INV-CLOUD-08` (vault/homes) (`T-CLOUD-06`, `T-CLOUD-07`) |
| **`C4`** | Universal streaming `imp state mirror` (`--from`, `--to`, `--follow`, `--status` over out-of-band `run/mirror_state.json` with `lag_events`/`lag_ms`/`bytes_synced` + pure 7-section injective `imp-state-parity-v1` SHA-256 digest), in-process `imp state backup`, and atomic `imp state migrate --cutover` (`maintenance_drain`, strict `read_only_fenced`, verified snapshot + `postgres.env.bak`, parity gate, opt-in HPKE `--secrets=transfer`) + 1-command `--rollback` (`source-resume`, `freeze-reverse`, `snapshot`) | `core/src/state/{mod.rs,parity.rs}`, `state/postgres/src/{mirror,mirror_tables,cutover}.rs`, `state/postgres/tests/state_mirror_migrate_test.rs`, `imp/src/{store_server,state_migrate}.rs` *(post-`W5`: `core/src/state/{mod.rs,parity.rs}`, `packages/postgres-store/**`, `imp/src/`)* | None *(HPKE `--secrets=transfer` wires `C3` helper when merged)* | `INV-CLOUD-08` (migrate), `INV-CLOUD-09`, `INV-CLOUD-10`, `INV-CLOUD-11` (`T-CLOUD-08..11`) |
| **`C5`** | 1 GiB cloud release-binary self-update profile (`allow_source_build = false`, streaming Ed25519+SHA-256 `imp upgrade`, `retain_slots = 3`, pre-migrate in-process `imp state backup`), additive `N <-> N+1` PG `min_reader_schema_version` contract, `system:cloud_health` (RAM/swap/disk/GCP 1 GB egress meter & conserve guard), and `cloud.*` / `state.*` host commands + `/api/{cloud,state}/*` routes | `state/postgres/src/schema.rs`, `packages/services/src/auto_update*.rs`, `imp/src/{supervise,host_commands,cli/upgrade}.rs`, `clients/web/src/{api_cloud.rs,lib.rs,server.rs}`, `imp/tests/cloud_upgrade_test.rs` | `C1`, `C4` | `INV-CLOUD-02` (upgrade), `INV-CLOUD-03` (egress), `INV-CLOUD-12` (`T-CLOUD-02`, `T-CLOUD-12`) |
| **`C6`** | Workbench & Demo UI integration: top-level Welcome `"Try Demo"` / `"Set up on Cloud (Free Tier)"` header + 4-step `<imp-drawer>` launcher (secret-free URL builder over `manifest.json`), `Settings -> Cloud & Migration` (health/egress, connect target, live ephemeral-SSE mirror + green SHA-256 parity badge, gated `OneWay` cutover & persistent rollback, opt-in secret sync), Path C loopback paste UI in `provider_onboarding.ts`, and Command Palette commands | `packages/workbench/ui/{cloud_launcher.ts,cloud_settings.ts,provider_onboarding.ts,settings.ts,omnibox.ts,shell.ts,tests/cloud_launcher.test.ts,tests/cloud_migration_cdp.test.ts}` *(post-`W5`: `packages/workbench/ui/**`)* | `C1`–`C4` *(parallel with `C5` against §6.3 typed schema; full E2E locked in `C7`)* | `INV-CLOUD-13`, `INV-CLOUD-14` (`T-CLOUD-13`, `T-CLOUD-14`) |
| **`C7`** | Three-tier anti-staleness verification harness: Tier 1 `verify_cloud_templates.sh` + `cloud_contract_drift_test.rs` + `doctor.sh` `cloud-template-parity` + hermetic `1 GiB` cgroup `verify_cloud_1gib_e2e.sh` in `test.sh` & `ci.yml`; Tier 2 OIDC weekly/pre-release `cloud-canary.yml` (AWS/GCP/Azure + `always()` teardown + 6-hourly orphan sweeper + `$1` budget check); Tier 3 `provider_auth_contract_test.rs` + weekly `provider-auth-canary.yml` | `tools/verify/{verify_cloud_templates.sh,verify_cloud_1gib_e2e.sh,doctor.sh,test.sh}`, `imp/tests/cloud_contract_drift_test.rs`, `packages/services/tests/{provider_auth_contract_test.rs,fixtures/provider_auth/**}`, `.github/workflows/{ci.yml,cloud-canary.yml,provider-auth-canary.yml}` | `C1`–`C6` *(static template lint may land right after `C1`)* | `INV-CLOUD-14`, `INV-CLOUD-15`, `INV-CLOUD-16` (`T-CLOUD-01`, `T-CLOUD-14..16`) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

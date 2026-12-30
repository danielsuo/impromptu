---
title: Multi-User & Multi-Store Coordination
status: review
summary: Personal and shared Stores, multi-swarm routing, RBAC, and unified UI.
updated: 2026-12-30
---

# Multi-User & Multi-Store Coordination

> **Architecture note (2026-12-30):** Following the Option B cutover
> ([`service-topology.md`](service-topology.md)), `clients/web/src/` is now a stateless
> static PWA host (`clients/web/src/static_host.rs`, `ui_plugin_dep_count = 0`) and
> Store HTTP/SSE lives in `packages/store_http/src/` (wired by
> `imp/src/store_server.rs`); all LOC caps/ratchets (including
> `ui_domain_api_loc`) are removed. Citations below to
> `clients/web/src/{server,sse,api*,mvp_*,*_rpc}.rs` reflect the pre-cutover snapshot.

**Status:** Active (`OD-1`..`OD-8` locked to their recommended defaults;
`M0`–`M3`, `M4.2`–`M4.3`, `M5.1`, `M5.3` landed; `M4.1` partial; `M5.2` & `M6`
completing). \
**Scope:** End-to-end architecture, security model, UI/UX contract, and
`M0`..`M6` execution arc for multi-user Impromptu built on **one Personal Store
plus `0..N` attached Shared Stores** (composing cleanly with hosted team
instances and outbound Linked Workbenches), multi-swarm agent routing,
identity/RBAC, and a high-density Google-Drive-style single Workbench ("Shared
spaces") + mobile UX. \
**Conventions:** `MUST`, `MUST NOT`, `SHOULD`, and `MAY` follow RFC 2119. Every
baseline citation is verified against repository `HEAD`. All `[planned]` items
are proposed; this slice modifies zero runtime code (`0 LOC` outside
`specs/multi-user.md` and `specs/README.md`) and is 100% open-source pure.

--------------------------------------------------------------------------------

## Executive Summary

1.  **Same coordination physics, shared substrate:** Multi-user Impromptu does
    not invent a second coordination protocol, federation mesh, or CRDT layer.
    Humans (`human:<id>`) and agents (`agent:<id>`) coordinate inside a Shared
    Store using the exact same typed `Node`s, `Edge`s, `StoreEvent`s,
    `waiting:<target>` tags, CAS preconditions, and `client_op_id` idempotency
    they already use in a Personal Store (`packages/store/`).
2.  **Personal Store + `0..N` attached Shared Stores:** Every user keeps a
    private **Personal Store** (local SQLite by default, or remote PostgreSQL /
    external `store/*` `core::rpc` v1 backend) and attaches zero or more
    **Shared Stores** (team projects, shared flywheels, or hosted team hubs). A
    hosted team deployment without personal laptops is the degenerate case of
    one multi-user instance serving one Shared Store. Single-user installs pay
    zero runtime, config, or chrome overhead.
3.  **Store is the primary confidentiality boundary:** Cross-store data flow is
    deny-by-default. An agent (such as Alice's `lead` or `cos`) attached to
    `personal`, `team-core`, and `team-ml` watches all of them concurrently with
    per-store cursors, binds every turn and tool call to the waking **origin
    Store** so replies never mis-route, and partitions transcripts, prefix
    forks, memory hydration, workspaces, and credentials by Store so a wake from
    `human:bob` in `team-core` never inherits or probes `personal`.
4.  **Fail-closed multi-runner & multi-principal safety:** Authoritative
    Store-side hooks and CAS-fenced TTL leases guarantee single-leader wake
    routing, cron firing, and merge/promote trains, plus at-most-once task
    claims across multiple users' instances and shared team runners. Canonical
    `human:<id>` identities replace `DEFAULT_HUMAN_PRINCIPAL` (`"human:owner"`),
    and controller-aware review gates prevent `agent:alice-*` from approving
    `human:alice`'s or another `alice`-owned agent's work.
5.  **One unified Workbench, invisible Store plumbing ("Shared spaces"):** With
    no shared spaces attached, Workbench renders zero extra controls or badges.
    With `1..N` shared spaces attached, users still keep **one** Chat, Brief,
    Tasks, Views, Approvals, and Omnibox — Personal items stay unbadged, shared
    items carry a compact shared-people glyph + `20..24 px` space pill, replies
    and creates in a shared space always show an inline `Shared · <Space>`
    audience chip (while unscoped new posts/tasks default fail-safe to
    **Personal** and Personal -> Shared uses an explicit `Share...` gate), a
    lightweight `?store=` space filter narrows focus (and powers multi-tab
    views), and unattached external Impromptu servers appear as outbound
    **Linked Workbenches** — all while keeping `(store_alias, id)` routing,
    drafts, outbox, caches, and degraded/revoked states strictly isolated.

--------------------------------------------------------------------------------

## 1. Topology, Non-Goals & Sibling-Spec Boundaries

### 1.1 Reference Topologies

```text
  Alice's instance (personal host)          Bob's instance (personal host)
  +------------------------------+          +------------------------------+
  | Unified UI + personal agents |          | Unified UI + personal agents |
  | (lead, cos, local workers)   |          | (lead, local workers)        |
  | primary: personal (SQLite)   |          | primary: personal (SQLite)   |
  +--------------+---------------+          +--------------+---------------+
                 |  scoped store/* over TLS (member token) |
                 +-------------------+  +------------------+
                                     |  |
                                     v  v
                     +----------------------------------+
                     | Shared Store: team-core          |
                     | (Store gateway + Postgres or     |
                     |  external store/* RPC backend)   |
                     | Authoritative hooks:             |
                     | ProtectedWrites, Rbac, ReviewGate|
                     | WakeRouter, AttentionCap, Tasks  |
                     +----------------+-----------------+
                                      ^
                                      | optional hosted UI + team runners
                     +----------------+-----------------+
                     | Team runner / hosted imp ui      |
                     | (agent:lead, worker-*, reviewer-*|
                     |  CronRuntime, PromoteTrain)      |
                     +----------------------------------+
```

All three supported deployments compose the same primitives:

-   **T1: Solo (default, unchanged):** One user, one local `personal` Store
    (`store.db`), local agents, `TenancyMode::SingleUser`. Zero extra tokens,
    services, or UI chrome.
-   **T2: Personal + attached Shared Stores (primary multi-user model):** Each
    user runs their own Impromptu instance backed by their private `personal`
    Store and attaches `1..N` remote Shared Stores (`[stores.<alias>]`). Users
    work across **Personal** and named **Shared spaces** inside one unified
    Workbench (desktop, PWA, or native mobile; narrowing to one space on demand
    via `?store=<alias>`), optionally attach selected personal agents (`lead`,
    `cos`) to `team-*`, and collaborate alongside teammates and optional
    dedicated team runners attached to the same Shared Store.
-   **T3: Hosted multi-user team instance:** Multiple humans authenticate
    directly to a shared `impromptu-ui` (via OIDC, trusted reverse proxy,
    Tailscale identity, or per-user device pairing) backed by one or more Shared
    Stores and shared team runners. A user `MAY` attach T3's Shared Store into
    their T2 Workbench as a shared space, register an unattached T3 URL as an
    outbound **Linked Workbench** (§6.1), or open T3 directly in a browser or
    native mobile pairing.

### 1.2 Explicit Non-Goals (v1)

-   **No parallel protocol or CRDT mesh:** No gossip bus, ActivityPub/Matrix
    bridge, client-side SQLite sync, or multi-master Store replication. Every
    Shared Store has one linearizable `StoreBackend` event log (`seq`) and CAS
    commit boundary.
-   **No cross-store graph joins or distributed transactions:** Edges `src` and
    `dst` stay local to one Store; cross-store promotion writes an explicit
    immutable provenance URI (`imp-store://<store_uid>/node/<id>@v<ver>`) in
    `body`, never a live cross-store `Edge` or two-phase commit.
-   **No transparent cross-org peering in v1:** External collaborators join a
    dedicated Shared Store as `Member` or `Guest` rather than federating two
    organizations' Stores. Signed cross-org store-to-store envelopes remain a
    post-v1 extension only if dedicated guest Stores prove insufficient.
-   **No anonymous public internet hosting:** Every Shared Store reader/writer
    is an authenticated principal; `[ui].allow_unauthenticated` is forbidden
    when `TenancyMode::MultiUser` is active.
-   **No runtime edits in this slice:** `0 LOC` in `core/`, `imp/`, `packages/`,
    `clients/web/`, `clients/mobile/`, and `tools/verify/`.

### 1.3 MECE Boundaries With Sibling Specifications

-   [`store.md`](store.md) owns domain-free `Node`/`Edge`/`NodeKind`/`EdgeKind`
    schemas, `GraphSchemaRegistry`, and `ProtectedWrites` mechanisms; this spec
    layers multi-user session auth, `SessionReadPolicy` channel/owner scoping,
    and a separate `packages/store_http/` HTTP/SSE transport without adding
    domain policy or HTTP/TLS dependencies to the `default = []`
    `packages/store/` leaf.
-   [`agent-types.md`](agent-types.md) owns `[agents.<id>]`, `[deploy.<name>]`,
    bundle inheritance, monotonic child attenuation, and
    `[deploy.<name>.stores.<alias>]` syntax; this spec defines multi-store
    identity, origin-store turn affinity, `mirror_children = false` enforcement,
    and cross-store confidentiality over those bindings.
-   [`cos.md`](cos.md) owns the Chief of Staff mandate, pulse rituals, and
    preference learning; this spec defines how `cos` (or any standing agent)
    triages across `personal` + `team-*` Stores without leaking `personal` state
    into shared threads.
-   [`trust.md`](trust.md) owns the calibrated-reliance model and autonomy
    ladder; this spec instantiates multi-principal alignment, provenance
    clamping, and cross-user blast-radius containment.
-   [`concentric-trust-rings.md`](concentric-trust-rings.md) owns Ring 0..3
    code/config trust and single-composition-root rules; this spec adds the
    orthogonal **principal and Store tenancy** axis (an untrusted Ring 3b repo
    or `Guest` caller never escalates Ring 1/3a capabilities).
-   [`tool-access.md`](tool-access.md) owns `DoorClass`, Tier 3 ceilings, and
    `request_tool_access` mechanics; this spec defines *which human* may approve
    a tool or elevation request in multi-user mode and adds turn-scoped Store
    capability clamping.
-   [`tailscale.md`](tailscale.md) owns single-owner `tailscale serve` HTTPS
    setup, `Tailscale-Funnel-Request` rejection, and QR onboarding; this spec
    defines multi-user tailnet identity mapping (`tailscaled` Unix-socket
    `whois` -> `human:<id>`) and tailnet-hosted Shared Store transport.
-   [`self-hosting-tiers.md`](self-hosting-tiers.md) owns `dev`, `daily driver`,
    and `deployed` binary/workspace isolation; this spec specifies single-leader
    `MergeTrain`/`PromoteTrain` ownership and per-user `dev` sandbox isolation
    when multiple users target a shared `deployed` tier.
-   [`workbench.md`](workbench.md) (with [`visual-style.md`](visual-style.md)
    and [`keyboard-shortcuts.md`](keyboard-shortcuts.md)) owns the shell frame,
    token/density budgets, `[[ui.pages]]`, Settings catalog, and shortcut
    budgets; this spec layers the unified "Shared spaces" indicators, the
    `N >= 2` space filter + `?store=`, unified Brief/Approvals, outbound Linked
    Workbenches, and Spaces/Members management within those budgets.
-   [`offline.md`](offline.md) owns the 3-layer read-through cache, IndexedDB
    schema, and causal outbox; this spec builds directly on its `(instanceId,
    principalHash, storeId)` partition to isolate multi-store drafts, queues,
    degraded states, and per-store revocation wipes.
-   [`mobile-native.md`](mobile-native.md) owns the Zone A/Zone B Capacitor
    architecture, `devices.db` pairing protocol, and HPKE `e2ee` / zero-content
    `wake` push relay; this spec specifies multi-principal pairing/OIDC,
    encrypted `route.store` deep links (keeping `wake` envelopes zero-content),
    and how Zone A (`instances`) composes with Zone B (Shared spaces & Linked
    Workbenches).

--------------------------------------------------------------------------------

## 2. Verified `HEAD` Baseline: Shipped Seams vs. Concrete Gaps

### 2.1 Substrate Already Landed at `HEAD`

-   **Store identity, policy & RPC (`packages/store/`):**
    -   `Caller`, `Handle::{Human, Agent, Role, Node}`,
        `canonical_{human,agent,caller}_principal`, `op_dedupe` /
        `client_op_id`, and `STORE_PRINCIPAL` (`src/backend.rs`).
    -   `StoreConfig`, `StoreAttachment`, `AttachedStore`, `StoreAdapter`,
        `caller_for_store_ctx` (per-alias `trusted["stores"][alias]`), and
        `StoreBackendKind::{Sqlite, Memory, Plugin}` (`src/adapter.rs`).
    -   `StoreRouter`, `StoreSlot`, and `store_tool_routed{,_meta}` accepting
        per-call `store: Option<String>` across the 15 graph/tag/event/commit
        tools (`src/tools.rs`).
    -   `StoreWatcher` and `StoreWatcherConfig` stamping `store_alias` onto
        emitted `store.event` and `steer` payloads (`src/watcher.rs`).
    -   `ProtectedWrites` (`store.commit.before`, priority `-100`),
        `PRIVILEGED_ROLE_TAGS`, `check_node_visibility_write`
        (`visibility:{owner_only,private,self}`), and HMAC-SHA256
        `{mint,verify}_store_auth_token` (`src/policy.rs`).
    -   `StoreServerAuth`, `SessionReadPolicy`, and `SessionScopedBackend`
        enforcing per-principal commit binding, `visibility:*` read/write/probe
        filtering, `restricted_tables`, `blobs/` + `artifacts/` no-clobber
        `file_action` confinement for non-human principals, and
        `allowed_siblings` on `store/*` RPC (`src/rpc_server.rs`,
        `src/rpc_server/auth.rs`).
-   **Multi-writer PostgreSQL backend (`packages/postgres_store/`):**
    -   `PostgresBackend` and `PostgresConfig` with `SslMode`,
        `ChannelBindingMode`, `PoolerMode` (direct, Neon, Supabase, PgBouncer),
        logical `scope` column partitioning, `LISTEN/NOTIFY` push + catch-up
        polling, `op_dedupe`, `blobs`, and `advance_after_cursor`
        (`src/{config,backend,server,listen}.rs`), reusing
        `impromptu_store::rpc_server`.
-   **RBAC, elevations, inbox, secrets & settings (`packages/services/`):**
    -   `TenancyMode::{SingleUser, MultiUser}`, `PrincipalRole::{Guest, Agent,
        Member, Admin, Owner}`, `InstructionProvenance::{Directive, Request,
        UntrustedData}`, `TrustedContext`, `ChannelAcl` (`channel_acls`),
        `ScopedStoreGuard`, and `Rbac` (`store.commit.before`, enforcing
        `enforce_channel_acls` and `status:suspended` / `role:revoked` /
        `rbac:denied`) (`src/rbac.rs`).
    -   Time-boxed CAS `Elevation` grants (`elevations`, `PowerGroup`,
        `approve_elevation` requiring human owner directive)
        (`src/elevations.rs`), typed `InboxNode` / `AttentionReason`
        (`src/inbox.rs`), AoD `ToolGrant`
        (`src/{tool_access,tool_access_aod}.rs`), 3-tier
        keychain/ChaCha20-Poly1305 vault (`src/secrets.rs`), and 6-layer
        `SettingsCatalog` (`src/settings.rs`).
-   **Symmetric actors & multi-store wiring (`packages/swarm/`):**
    -   Symmetric `human:<id>` and `agent:<id>` `Actor` nodes (`src/actors.rs`),
        `DeployStoreBinding` (`mode: StoreAccessMode::{Ro, Rw}`, `primary`,
        `watch`, `watch_targets`, `mirror_children`) (`src/agent_types.rs`),
        `wire_store_agent_lifecycle` with per-alias `DeferredWatcherCursor` over
        `watcher_cursors`) and `StoreRouter` registration for `agent_*` and the
        13 `SWARM_DOMAIN_TOOL_NAMES` tools (`src/actor_bridge/store_wiring.rs`,
        `src/tools.rs`, `src/edges.rs`).
    -   `WakeRouter`, `AttentionCap`, `ReviewGate` (`block_self_approve`),
        `PathLocks`, `RoleForkCoordinator` (`ForkPrefixSnapshot`,
        `SideQuestionGuard`), `TaskDispatcher` (`task_dispatch_entries`),
        `HostPlacementConfig`, `UiReadMarker` (`ui_read_markers`), and
        `MessageReaction` (`message_reactions`).
-   **Domain plugins (`packages/{tasks,views,diff,knowledge}` and
    `packages/{cron,flywheel,net,telemetry}`):**
    -   Host-owned out-of-band `ToolCallEnvelope.trusted` and
        `EventEnvelope.trusted` (`core/src/plugin/lifecycle.rs`) forwarded via
        `FORWARDED_TRUSTED_KEYS` in
        `packages/turn/src/plugin/runtime/tool_proxy.rs`, plus optional
        `store: Option<String>` on `task_*` (`TaskStoreSlot`), `view_*`
        (`ViewsStoreSlot`), and `diff_*` (`DiffStoreSlot`); caller
        `selection[principal]`, `WorkbenchScope::{Personal, Shared}`, and
        `federated_store_badge` validation on cross-store `ViewClass`es
        (`packages/views/src/{model,lifecycle}.rs`); caller-scoped
        `diff_progress` (`progress_node_id`) and non-human self-resolve veto in
        `DiffPolicy` (`packages/diff/src/{refs,policy}.rs`);
        `visibility:{board,owner_only}` and active `role:owner` checks in
        `packages/knowledge/src/{index,tools}.rs`; `TriggerScopeKey.tenant_id`
        in
        `packages/cron/src/contract.rs`; `PromoteTrain` and
        `MergeTrainCoordinator` in `packages/flywheel/src/`; `NetPluginConfig`
        and `SafeNet` in `packages/net/src/`; `UsageEventRecord` in
        `packages/telemetry/src/usage_events_store.rs`.
-   **UI server, client cache & mobile (`clients/web/`, `packages/workbench/ui/`,
    `clients/mobile/`):**
    -   `MountedStore`, `GET /api/stores`, `POST /api/store`, `?store_id=`
        routing, and `GET /api/state?stores=...` tagging rows with `store_id`
        (`clients/web/src/multistore.rs`); multi-store `GET /api/events?stores=...` with
        per-store cursors and viewer-keyed `chrome_summary` (`clients/web/src/sse.rs`);
        viewer-hashed `DomainRevTable` overlays (`clients/web/src/rev_table.rs`);
        `ViewerIdentity` (`clients/web/src/api_tasks_view.rs`).
    -   `trusted_proxy_middleware`, Bearer-only CORS, CSRF checks, and
        `x-impromptu-principal` pinning for `AuthContext::Device`
        (`clients/web/src/auth.rs`); Store-isolated `0600` `<auth_dir>/devices.db` with
        `DeviceScope::{Owner, ReadOnly}`, rotating refresh tokens, 15-minute
        `imp_ui_session`, and 2 s SSE revocation polling
        (`clients/web/src/device_auth.rs`).
    -   Client IndexedDB (`clients/web/core/idb.ts`) and draft storage
        (`packages/workbench/ui/offline_cache.ts`,
        `imp-wb-v2:<instanceId>:<principalHash>:<storeId>:drafts`) already
        partitioned by `(instanceId, principalHash, storeId)`, with matching
        `PrincipalHash` in
        `clients/mobile/ios/Sources/ImpromptuIOSCore/InstanceRegistry.swift` and
        client-side PKCE scaffolding in `clients/mobile/ios/App/SSOAuthController.swift`
        targeting `/api/auth/oidc/start`.

### 2.2 Concrete Gaps at `HEAD`

1.  **No turn-scoped origin-store affinity:** `StoreRouter::resolve(None)`
    always returns `self.primary_alias` (`packages/store/src/tools.rs`).
    `TaskStoreSlot`, `ViewsStoreSlot`, and `DiffStoreSlot` default `store: None`
    to `host.store_target` (`IMP_STORE_TARGET`), ignore per-alias caller
    identities, and accept arbitrary direct file/URI targets in `store`.
    `packages/knowledge` tools (`knowledge_{create,update,read,search}`),
    `request_tool_access`, `elevation_*`, and `get_input` lack per-store routing
    altogether. A wake from `team-core` whose model call omits `store` silently
    writes to `personal`.
2.  **Shared transcript, prefix-fork, prompt-cache, activity & child bleed:** A
    standing agent shares one `TurnState` message history, one `Tape`, one
    compaction summary, one `ForkPrefixSnapshot` directory (`fork_prefixes/`),
    and one startup `MemoryContext` across every attached Store.
    `TurnStartSystemCache::scope_key`
    (`packages/turn/src/plugin/runtime/tool_proxy.rs`) keys cached `fail_open`
    `(prepend_system, append_system)` additions only by `(spawn_id, principal,
    role)`, without store/partition scope. `handle_presence_lifecycle`
    (`packages/swarm/src/actor_bridge/store_wiring.rs`) loops over all attached
    `stores` on every turn event, broadcasting `record_turn_start` (including
    active thread/node refs extracted from `user_input` in
    `packages/swarm/src/activity.rs`), `promote_turn_thinking`,
    `record_turn_tool_call`, and cursor commit/discard to non-origin Stores.
    `ForkState.decisions` keys by `(trunk_bare, wake_seq)` without `store_alias`
    (`packages/swarm/src/role_fork.rs`), colliding across Stores.
    `DeployStoreBinding.mirror_children` is parsed (`agent_types.rs`) but not
    yet enforced: `imp/src/wiring/store_swarm.rs` puts all non-primary Stores in
    untagged `ActorBridgeConfig::extra_stores` and passes `--store` plus every
    `--stores` in `SpawnConfig.default_process_args` (forwarded in
    `packages/swarm/src/spawn/proc_launch.rs`).
3.  **Single-secret local RPC auth, no multi-user remote Store gateway:**
    `StoreServerAuth` authenticates one shared 32-byte `IMP_STORE_ADMIN_TOKEN`
    over stdio or a local Unix socket (`packages/store/src/rpc_server/auth.rs`);
    `packages/postgres_store` connects with one DB DSN and exposes no networked
    multi-user TLS endpoint, per-user token issuance, or per-member revocation.
4.  **HTTP identity & server-side read filtering gaps:**
    -   For `AuthContext::Static` (or unauthenticated loopback),
        `resolve_http_caller` trusts client-supplied `x-impromptu-principal` and
        otherwise returns `human_caller()` (`"human:owner"`), while
        `PROXY_USER_HEADERS` supply display/viewer hints rather than verified
        login principals (`clients/web/src/auth.rs`). Server-side `/api/auth/oidc/*`,
        trusted-proxy login, Tailscale `whois`, and user invites do not exist.
    -   `ProtectedWrites` (`packages/store/src/policy.rs`) sets `is_privileged =
        is_store || is_human`, letting *any* `human:*` (including `Member` and
        `Guest`) bypass `visibility:owner_only`, `is_protected_node_id`,
        `check_tag_grant` (including `PRIVILEGED_ROLE_TAGS`), `node.owner`
        reassignment, `is_human_only_table`, and `is_self_pk_table` (such as
        `watcher_cursors` in `packages/swarm/src/edges.rs`, which
        `Rbac::validate_op` passes through via `_ => Ok(())`);
        `Rbac::check_target_id_and_tags` blocks non-owners from self-granting
        `role:owner` on `human:*` but not `role:admin` or `role:editor`.
    -   `SessionReadPolicy` checks `is_human` (not Store `Owner`) for
        `visibility:owner_only`, lets any `*is_human` bypass `blobs/` and
        `artifacts/` prefix confinement in `authorize_file_read` and
        `authorize_file_write_noclobber`, and does not enforce `channel_acls` on
        reads or watches (`packages/store/src/rpc_server/auth.rs`). `clients/web/src`
        connects as admin/in-process (`AllowAll`), checks `visibility:*` only in
        selected feed/rev paths (`feed_cache.rs`, `rev_classify.rs`), and does
        not enforce `channel_acls` across
        `/api/{feed,tasks,inbox,state,events,blobs,read}`.
    -   `ScopedStoreGuard::check` requires `Owner` directive or active
        `kanban_writes` elevation for non-owner `WriteNode`/`WriteEdge`, grants
        `default_channel_read` to any non-`UntrustedData` caller, and denies all
        writes under `UntrustedData` (as do `POST /api/reply` and
        `Rbac::validate_commit_at` for `PrincipalRole::Guest`, while
        `TrustedContext::for_turn` assigns `InstructionProvenance::Request` to
        any key present in `MultiUser.members`), and
        `TrustedContext::effective_role` clamps `Admin` under `Request`
        (`packages/services/src/rbac.rs`).
        `resolve_ui_trusted_context` (`clients/web/src/api.rs`),
        `build_control_authorizer` (`imp/src/wiring/store_swarm.rs`), and
        `build_agent_trusted_context` (`imp/src/wiring.rs`) all load static
        `RbacConfig` rather than per-Store membership, fall back to
        `"human:owner"`, and attribute every `agent:*` caller's `initiating`
        principal to that owner (while `wire_tool_access_with_cfg` binds
        `store_runtime_allow` and `register_request_tool_access` to the single
        primary Store and calls `sync_tools_into_store` as `human_caller()`).
5.  **Pervasive `DEFAULT_HUMAN_PRINCIPAL` & single-controller assumptions:**
    `"human:owner"` remains a fallback across
    `packages/store/src/{backend,memory,sqlite,store}.rs`,
    `packages/store/src/rpc_server/auth.rs`,
    `packages/postgres_store/src/backend.rs`,
    `packages/swarm/src/{conversation,migrate,read_markers,waiting}.rs`,
    `packages/swarm/src/{waiting_sync,channel_consolidate}.rs`,
    `packages/swarm/src/actor_bridge/escalation.rs`,
    `packages/tasks/src/{review,tools,query}.rs` (`ViewerHandles::default()`
    matches `"owner"` and `"human"` for every viewer),
    `packages/knowledge/src/tools.rs`,
    `packages/flywheel/src/{config,lib,source}.rs`, `imp/src/wiring.rs`,
    `imp/src/wiring/store_swarm.rs`, and
    `clients/web/src/{api_reactions,api_settings,api_tasks_view}.rs` plus
    `clients/web/src/{tasks_pipeline,flywheel_index}.rs` (and
    `external_pause_state_ids` in `packages/swarm/src/task_dispatch.rs`).
    `ReviewGate` and `check_not_self_approver` (in both
    `packages/swarm/src/review_gate.rs` and `packages/tasks/src/review.rs`)
    check
    direct actor equality, not whether `agent:alice--rev` and `human:alice`
    share a human controller.
6.  **No cross-instance leader/task leases:** Two instances opening the same
    `PostgresBackend` race on `after_cursor` in `StoreHooks` (and
    `StoreBackend::advance_after_cursor` in `packages/store/src/backend.rs`
    updates out-of-band without `Store::commit` preconditions or fencing), run
    duplicate `CronRuntime` timers, compete in `TaskDispatcher` and
    `PromoteTrain`, and lack per-task execution-domain routing or
    team-vs-personal quota columns on `UsageEventRecord`.
7.  **No unified Shared-spaces UI, space filter, or Linked Workbenches:** `POST
    /api/store` mutates process-global `AppState.active` for all connected
    browsers and rejects `store` in `POST /api/reply` body
    (`clients/web/src/{multistore,api}.rs`). `packages/workbench/ui/` never consumes
    `mounted_stores` or `/api/stores`, has no unified multi-space feed/tasks/
    Brief/Approvals merge, shared-space row/composer indicators, `?store=` space
    filter, outbound Linked Workbenches, `human` `@mention` kind (`mentions.ts`
    supports only `'agent' | 'role'`), per-user settings split, or
    Create/Join/Members UI.

--------------------------------------------------------------------------------

## 3. Data, Store & Identity Model

### 3.1 Store Classes & Canonical Identifiers

Every Store has three distinct identifiers that `MUST NOT` be conflated:

-   **`store_uid` (immutable global ID):** Random 128-bit lowercase hex ID (`32`
    hex chars from `generate_store_uid` / `is_valid_store_uid` in
    `packages/store/src/backend.rs`) generated when the Store is initialized and
    exposed on `sync_meta` / `x-imp-store-uid`. Used for cache integrity,
    cross-store provenance URIs, and token audience binding.
-   **`store_id` / `alias` (local mount slug):** Validated ASCII identifier
    (`validate_identifier` in `packages/store/src/store.rs` accepts
    `[A-Za-z0-9_-]{1,64}`; newly mounted space aliases tighten `[planned]` to
    lowercase `^[a-z0-9][a-z0-9_-]{0,31}$` and reserve `all` for multi-store
    `stores=all` / `store:all` queries) naming a mounted Store inside one user's
    `config.toml` and URLs (`personal`, `team-core`). `DEFAULT_STORE_ALIAS`
    (`"default"` in `packages/store/src/adapter.rs`) remains valid for
    zero-migration single-store configs.
-   **`display_name` (human label):** Store-owned metadata in `node:store:meta`
    (e.g., `"Core Runtime"`), editable by Store `Owner`/`Admin`, rendered as the
    user-facing **Shared space** name in badges, filters, and invites; never
    used as a security identifier.

Each Store declares a `StoreProfile` `[planned]` in `node:store:meta`:

-   `personal`: `TenancyMode::SingleUser { owner: "human:<me>" }`. Default
    primary Store on every personal install. Never accepts non-owner human
    members unless explicitly converted (forbidden in-place; users create a
    separate Shared Store instead so private history is never accidentally
    exposed).
-   `shared`: `TenancyMode::MultiUser` backed by `store_members` (§5.2). Hosted
    behind an authenticated `store/*` gateway over SQLite (small single-host
    teams), PostgreSQL (`packages/postgres_store`), or any external
    `StoreBackendKind::Plugin` implementing `core::rpc` v1 `store/*`.

### 3.2 Principal, Handle & Ownership Grammar

`packages/store/src/backend.rs` preserves its exact single-colon `Handle`
grammar
(`human:<id>`, `agent:<id>`, `role:<r>`, `node:<id>`), tightening `[planned]`
actor-ID minting rules on multi-user Stores to eliminate namespace and fork
collisions:

-   **Disjoint `--` delimiter & fork-safe lengths:** Member IDs `<owner>` match
    `^[a-z0-9](?:[a-z0-9._-]{0,22}[a-z0-9])?$` (`1..24` bytes) and MUST NOT
    contain `--`; unprefixed shared team-agent `<name>` matches
    `^[a-z0-9](?:[a-z0-9._-]{0,46}[a-z0-9])?$` (`1..48` bytes) and MUST NOT
    contain `--`; user-owned attached agent local `<name>` matches `1..24` bytes
    and MUST NOT contain `--`. Consequently `human:alice--ops` and unprefixed
    team `agent:alice--lead` are structurally impossible, `<owner>--<name>` is
    at most `50` bytes with a unique `--` split, and appending the `-f-<hex>`
    suffix in `next_fork_principal` fits within `MAX_FORK_PRINCIPAL_LEN = 64`
    (`packages/swarm/src/role_fork.rs`) without truncating `<owner>--`.
-   **Reserved tokens & human/agent bare-ID uniqueness:** Reserved bare tokens
    (`store`, `system`, `plugin`, `agent`, `role`, `human`, `owner`, `local`,
    `user`, `you`, `all`, `personal`, `team`) are rejected for multi-user member
    IDs. On a Shared Store, `Rbac` rejects registering a team `agent:<id>` whose
    `<id>` matches an existing `human:<id>` (or a `human:<id>` matching an
    existing team `agent:<id>`), preventing bare `@<id>` fan-out collisions in
    `extract_mentions_and_roles` (`packages/swarm/src/wake_router.rs`); if a
    legacy Store already has both, autocomplete emits explicit `@human:<id>` /
    `@agent:<id>`.

1.  **Humans (`human:<id>`):**
    -   Stable per-Store canonical principal (`human:alice`, `human:bob`),
        backed by `node:human:<id>` (`tags = ["actor", "human", ...]`) and a
        `store_members` row carrying immutable external subject binding
        (`(issuer, sub)` for OIDC/Tailscale, or `member_uid` for invite/device
        accounts) so display-name or email changes never orphan ownership.
    -   In a solo `personal` Store, `human:owner` remains supported when no
        named `human:<id>` is configured; once a user sets their handle (or
        signs in), `human:alice` is canonical and `human:owner` is rejected on
        every `shared` Store.
2.  **Shared team agents (`agent:<name>`, no `--`):**
    -   Run on shared team infrastructure using team credentials (e.g.,
        `agent:lead`, `agent:reviewer-1`, `agent:worker-task-42`).
    -   Carry **no** `owned_by -> human:*` edge (no single human controller);
        managed only by Store `Owner`/`Admin` (or `roster_admin` elevation).
3.  **User-owned agents attached to a Shared Store (`agent:<owner>--<name>`):**
    -   When `human:alice` attaches her personal `lead` or `cos` to `team-core`,
        it `MUST NOT` claim `agent:lead` (which would collide with `human:bob`'s
        `lead` and with the team's `agent:lead`). Instead, its per-attachment
        `principal` in `team-core` is namespaced under Alice's member ID using
        the reserved `--` delimiter: `agent:alice--lead`, `agent:alice--cos`,
        `agent:alice--worker-99` (valid single-colon `Handle::Agent`, fitting
        `MAX_FORK_PRINCIPAL_LEN = 64` with `-f-<hex>` fork suffixes).
    -   The Shared Store's `Rbac` commit hook enforces namespace binding: only a
        session bound to `human:alice` (or an attenuated token delegated by
        `human:alice` for `agent:alice--<name>`) may register, heartbeat, or
        commit as `agent:alice--*`. Every `node:agent:alice--<name>` —
        **including every child/fork spawned by an `alice`-owned agent** — MUST
        atomically commit an immutable `owned_by` edge `agent:alice--<name>
        --owned_by--> human:alice` at registration (`human:bob` can never mint
        or spoof `agent:alice--*`). The `owned_by` edge is the single
        authoritative ownership fact (zero duplicated `body.controller` field,
        giving `O(1)` edge lookup in `store.commit.before`).
    -   Inside Alice's own `personal` Store, the exact same running process
        keeps its short principal `agent:lead` (or `agent:cos`) via
        `StoreAttachment.principal` and `caller_for_store_ctx`.
4.  **Roles (`role:<r>`) & channel leadership (`leads` edges):**
    -   `role:*` handles are strictly **Store-local**. On a Shared Store:
        -   Team agents hold unprefixed operational roles (`role:lead`,
            `role:reviewer`, `role:worker`, `role:pm`) only when granted by a
            Store `Owner`/`Admin`.
        -   User-owned agents attached to a Shared Store default to **no**
            ambient `role:lead` or `role:worker` tag (`role = None` on the
            shared `StoreAttachment`). They wake on direct `@alice--lead`
            mentions, threads they participate in, tasks explicitly
            `assigned_to` / `review_by` them, and `waiting:agent:alice--lead` or
            owner-configured delegation triggers (e.g., assisting `@alice`).
        -   A Store `Owner`/`Admin` `MAY` explicitly assign a user-owned or team
            agent as a channel responder via `agent:<id> --leads-->
            node:channel:<topic>` or grant `role:reviewer` (still subject to
            controller self-approval veto, §5.4). `WakeRouter` never broadcasts
            unmentioned `#main` posts to arbitrary users' attached personal
            leads.

### 3.3 Shared-Store Attachment Configuration

User `config.toml` adds `[identity]` `[planned]` and additive `[planned]` fields
on existing `StoreAttachment` (`[stores.<alias>]`,
`packages/store/src/adapter.rs`) and `DeployStoreBinding`
(`[deploy.<name>.stores.<alias>]`, `deny_unknown_fields` in
`packages/swarm/src/agent_types.rs`), plus optional `[ui.linked_workbenches.*]`
`[planned]` (§6.1), with zero breaking changes to single-store `[store]`
(`DEFAULT_STORE_ALIAS = "default"`):

```toml
[identity]                         # [planned] optional in solo; required shared
principal = "human:alice"

[store]                            # primary (DEFAULT_STORE_ALIAS = "default",
alias = "personal"                 # or explicit alias "personal" [planned])
path = "~/.local/state/impromptu/store.db"

[stores.team-core]                 # remote Shared Store attachment
url = "https://store.example.org/stores/team-core"          # [planned]
store_uid = "0195c8a47f2b7d3e9a1044c2e8b16f05"              # [planned] 32-hex
credential = "secret:store/team-core"                       # [planned] vault
principal = "human:alice"                                   # landed

[deploy.lead]
type = "lead"
lifecycle = "standing"

[deploy.lead.stores.personal]
primary = true                     # landed
mode = "rw"                        # landed
watch = true                       # landed

[deploy.lead.stores.team-core]
mode = "rw"                        # landed (or "ro" for passive triage cos)
principal = "agent:alice--lead"    # [planned] default on profile = "shared"
watch = true                       # landed
watch_targets = ["agent:alice--lead"]  # landed
mirror_children = false            # landed field; default false on shared
context_partition = "isolated"     # [planned] never shares personal Tape
quota_scope = "team_or_deny"       # [planned] | personal_capped | personal
```

Credentials `MUST` live in `packages/services/src/secrets.rs` (OS Keychain or
`0600` `secrets.vault`), never inline in `config.toml` or `argv`.

--------------------------------------------------------------------------------

## 4. Multi-Store / Multi-Swarm Agent Routing & Execution

### 4.1 Concurrent Multi-Store Watching & Per-Store Cursors

A standing agent (`lead`, `cos`, `reviewer`, or custom `[agents.<id>]`) attached
to `K` Stores runs `K` independent `StoreWatcher` sources in one agent process
(`packages/swarm/src/actor_bridge/store_wiring.rs`):

1.  **Per-store durable cursors:** Each attachment `alias` maintains its own
    `DeferredWatcherCursor` backed by *that* Store's `watcher_cursors` row keyed
    by the agent's canonical principal *in that Store* (`agent:lead` in
    `personal`, `agent:alice--lead` in `team-core`). Cursor advancement remains
    deferred until `turn.done` (with `MAX_WAKE_CRASH_ATTEMPTS = 3`), giving
    at-least-once delivery per Store with zero cross-store `seq` confusion.
2.  **Envelope provenance (`WakeOrigin`) `[planned]`:** Every `store.event` and
    `steer` emitted by `StoreWatcher` stamps server/host-derived,
    model-immutable fields: `store_alias`, `store_uid`, `seq`,
    `recipient_principal`, `initiating_principal`, `provenance` (`directive |
    request | untrusted_data`), `channel`, and `thread_id`.
3.  **Fair scheduling & failure isolation:** When wakes arrive simultaneously
    across multiple Stores, the scheduler prioritizes urgent owner `personal`
    wakes first, then weighted round-robin across ready `shared` Stores so a
    noisy `team-core` channel never starves `personal` or `team-ml`. A
    disconnect, `401`/`403` revocation, or `5xx` outage on `team-core` backs off
    only `team-core`'s watcher and marks that slot degraded without restarting
    the agent or delaying `personal` turns (extending the existing
    `store_alias.is_some()` non-fatal path in `packages/store/src/watcher.rs`).
4.  **Strict mid-turn `steer` boundary:** Mid-turn `steer` previews are injected
    into an active turn **only** when `ev.store_alias ==
    active_turn.store_alias` and `ev.partition_key ==
    active_turn.partition_key`. Cross-store wakes are queued for a separate turn
    (or dispatched to an isolated per-store fork).

### 4.2 Turn-Scoped Origin-Store Reply & Write Affinity

**Invariant (Origin-Store Affinity):** Whenever a turn is triggered by an event
from Store `S` (including trunk turns, ephemeral prefix forks, queued
follow-ups, `fork_recovery` replays, `InReviewReconciler` passes, and `/btw`
side-question branches), every store-routed tool call that omits `store` `MUST`
resolve to `S` using the agent's bound principal for `S` — never to
`primary_alias` unless `S == primary_alias`.

Mechanism (`[planned]`, `0 LOC` in `core/`):

1.  **`TurnStoreScope` on `&mut Context` (`packages/turn/src/engine.rs`):**
    Because `Func` callbacks receive only `Option<&Context>` via `Input::ctx()`
    while `set_trusted` / `remove_trusted` require `&mut Context`
    (`packages/turn/src/turn/context.rs`), the turn engine itself extracts a
    registered host-derived `TurnStoreScope` from the triggering `Event` before
    emitting `turn.start`, writes it to `ctx.set_trusted("turn_store", ...)`
    (and stamps `store_alias` on the `turn.start` payload), and unconditionally
    calls `ctx.remove_trusted("turn_store")` in `finish_turn` (covering normal
    done, denied, error, and cancel — still `0 LOC` in `core/`):
    ```json
    {
      "origin_alias": "team-core",
      "origin_uid": "0195c8a47f2b7d3e9a1044c2e8b16f05",
      "origin_profile": "shared",
      "origin_remote": true,
      "acl_hash": "9f31c2e4a8b0176d",
      "allowed_read": ["team-core"],
      "allowed_write": ["team-core"],
      "initiating_principal": "human:bob",
      "provenance": "request"
    }
    ```
    Interactive CLI/REPL turns with no `store_alias` set `origin_alias =
    primary_alias`. Forked `inproc://` children carry their own `Context`
    `TrustedConfig` map, keeping concurrent turns isolated without shared locks.
2.  **`StoreRouter` & unified alias resolution:**
    `StoreRouter::resolve_for_turn(store_arg, trusted)` resolves `None` to
    `turn_store.origin_alias` (falling back to `primary_alias` only when
    `turn_store` is absent), checks `allowed_read` (for `DoorClass::Read` tools)
    or `allowed_write` (for `TwoWay`/`OneWay` tools, also rejecting
    `StoreAccessMode::Ro` slots), and resolves `Caller` via
    `caller_for_store_ctx(trusted, Some(&slot.alias), ...)`. Unknown or
    disallowed aliases fail closed with `permission denied` — never falling back
    to `primary_alias`.
3.  **100% tool-surface coverage:** All store-touching tools route through the
    same `TurnStoreScope` + pre-authorized attachment map (arbitrary direct
    filesystem paths and raw URIs in tool `store` args are rejected for agents):
    -   `packages/store` (`StoreRouter`):
        `node_{put,get,delete,query,tag,untag}`, `edge_{put,delete,list}`,
        `tags_{list,apply,query}`, `event_emit`, `events_since`, `commit`.
    -   `packages/swarm` (`store_wiring.rs`, `tools.rs`): `store_reply`,
        `store_conversation`, `store_fork`, `store_branch_lineage`,
        `set_waiting_on`, `store_react`, `channel_{subscribe,unsubscribe}`,
        `node_{readiness,merge}`, `tags_{merge,similar}`, `store_migrate`,
        `agent_{upsert,list}`, `set_working_on`, plus `agent_send` /
        `agent_spawn` (defaulting target roster and child Store to
        `origin_alias`).
    -   `packages/{tasks,diff,views,knowledge,cron}`: `task_*`, `diff_*`,
        `view_*`, `knowledge_{create,update,read,search}` (adding optional
        `store: Option<String>`), and `cron` trigger tools. For OOP plugin
        processes, `packages/turn/src/plugin/runtime/tool_proxy.rs` adds
        `"turn_store"` to `FORWARDED_TRUSTED_KEYS`, forwarding `TurnStoreScope`
        out-of-band on the already-landed `ToolCallEnvelope.trusted` and
        `EventEnvelope.trusted` maps (`core/src/plugin/lifecycle.rs`) without
        mutating model-writable `args["store"]` and with `0 LOC` in `core/`;
        the host also pre-validates any explicit `args["store"]` against
        `allowed_read`/`allowed_write` before `tools/call` and binds per-alias
        `(target, auth_token, principal)` in plugin host config.
    -   `packages/services`: `request_tool_access`, `store_runtime_allow`,
        `ToolAccessRuntime` (resolving per-store `ToolGrant` rows and dynamic
        `TrustedContext` from `TurnStoreScope` via the active `StoreRouter`
        rather than only the startup primary Store),
        `elevation_{request,drop,list}`, `get_input`, and `wait` target
        `origin_alias` (with host-execution tool approvals routed per §5.4).
4.  **Forks, follow-ups & `/btw`:** `RoleForkCoordinator` propagates
    `IMP_ORIGIN_STORE_ALIAS=<S>` and `IMP_ORIGIN_STORE_UID=<uid>` to every
    spawned prefix fork, stamps `store_alias` on `FORK_FOLLOWUP_SOURCE` and
    `FORK_RECOVERY_SOURCE` wakes, and namespaces `ForkState.decisions`,
    `orphan_monitors`, `pending_exit_seqs`, and `settled_seqs` by `(store_alias,
    trunk_bare, wake_seq)`. `/btw` side-question branches (`SideQuestionGuard`,
    [`btw-command.md`](btw-command.md)) pin both `(store_alias == S, thread_id
    == B)` so a `/btw` in `team-core` replies only on branch `B` in `team-core`
    and rejects writes everywhere else.
5.  **Prompt cue (defense in depth, never sole guard):** Turn wake headers
    include `[store: team-core | as: agent:alice--lead | from: human:bob]` with
    `(request)` provenance so the model has explicit grounding alongside
    structural enforcement.

### 4.3 Cross-Store Confidentiality Firewall & Explicit Promotion

**Invariant (No Implicit Cross-Store Bleed):** A turn whose origin is Shared
Store `S` `MUST NOT` load, inherit, read, write, or mirror any data or turn
activity from/to `personal` or any sibling Shared Store `S' != S`, and `MUST
NOT` access the host owner's local files, shell, workspace, secrets, or private
MCP/plugin tools — **even if a remote Shared Store claims `initiating_principal
== host_owner` and `provenance == Directive`** (since a compromised remote Store
server could forge wake headers; see `TH-10` in §7).

1.  **Partitioned transcripts, Tapes, prompt caches, compaction & forks:**
    -   Each standing agent maintains a disjoint `(store_alias, trust_tier,
        acl_hash)` session partition (`trust_tier` in `{owner, shared}`):
        -   Per-partition Tape path under `state_dir/partitions/`:
            `<store_alias>/<trust_tier>/<acl_hash>/tape.jsonl`
        -   Disjoint in-memory `TurnState` (`messages`, `compaction` state in
            `packages/compaction`), checkpoint files
            (`packages/swarm/src/checkpoint.rs`), and
            `fork_prefixes/<store_alias>/<trust_tier>/<acl_hash>/` snapshots.
        -   `TurnStartSystemCache::scope_key`
            (`packages/turn/src/plugin/runtime/tool_proxy.rs`) appends
            `(origin_alias, trust_tier, acl_hash)` from `trusted["turn_store"]`
            so a `fail_open` plugin timeout never replays cached `personal`
            `(prepend_system, append_system)` additions into a `team-core` turn.
        -   Only opaque IDs (`last_committed_{turn_id,session_id}`) and
            partition-relative keys (never raw absolute host filesystem paths in
            `last_committed_{tape_path,prefix_path}`) are written to a Shared
            Store's actor node; host paths resolve locally under
            `state_dir/partitions/` and never reference `personal`'s Tape.
    -   Consequently, a `team-core` wake from `human:bob` (or from `agent:lead`
        in `team-core`) starts from a clean `team-core/shared/<acl_hash>` prefix
        containing only the base agent prompt, `team-core`-authorized tool
        specs, and prior `team-core` turns with matching `acl_hash` (so a
        restricted `#security` turn never enters a prefix reused in `#general`).
    -   Even when `human:alice` posts in `team-core`, her `alice--lead` runs in
        `team-core`'s partition (not `personal`'s), preventing accidental
        quotation of private `personal` notes into a shared thread.
2.  **Partitioned memory, turn-activity presence & telemetry:**
    -   `packages/knowledge` startup hydration (`MemoryContext`), dream
        distillation (`packages/tape`), and lightbulb/friction signals bind
        strictly to `origin_alias`; `personal` knowledge nodes never hydrate
        into `team-core` turns, and `team-core` turns never auto-write lessons
        into `personal`.
    -   `handle_presence_lifecycle`
        (`packages/swarm/src/actor_bridge/store_wiring.rs`) scopes
        `record_turn_start`, `promote_turn_thinking`, `record_turn_tool_call`,
        `clear_interrupted_turn`, `record_turn_end_bounded`, and
        `DeferredWatcherCursor` commit/discard strictly to `origin_alias` (other
        attached Stores receive only idle liveness heartbeats and `app.shutdown`
        offline transitions — never `personal` active thread/node IDs, tool
        names, or thinking state).
3.  **Capability clamping on shared-Store wakes (untrusted-server safe):**
    -   On **every** wake where `origin_profile == "shared"` (regardless of
        remote-supplied `initiating_principal` or `provenance`, including on
        remote attachments where the server could spoof `human:alice`),
        `ToolAuthorizer` clamps the turn to:
        -   `allowed_read = [S]`, `allowed_write = (mode == Rw ? [S] : [])`;
        -   zero `personal` Store tools and zero sibling `S'` tools;
        -   zero host-local `fs`, `shell`, `workspace`, local `git`, local
            `mcp`, `plugin_setup`, or host-owner `secrets` tools by default.
            Executing code/fs tools for a shared-Store turn requires **either**
            (a) running inside a dedicated, credential-free isolated container/
            VM sandbox explicitly opted into `shared_execution = true` on that
            binding, **or** (b) a local host-side approval / locally verified
            owner approval token signed by `human:alice`'s own UI/device (never
            satisfied by a remote Store event field alone);
        -   when `initiating_principal != host_owner` or `provenance !=
            Directive` (or when `origin_remote == true` without local owner
            initiation), `request_tool_access` for host-local capabilities is
            hard-refused on preflight (cannot spam `human:alice` to grant
            `human:bob` or a compromised Store shell access on Alice's laptop).
4.  **Owner-initiated cross-store reads (`personal` -> `team-*`):**
    -   During a `personal` turn initiated directly by `human:alice`
        (`provenance == Directive`), `TurnStoreScope` sets `allowed_read =
        [personal, ...attached_shared_stores]` and `allowed_write = [personal]`.
        Thus Alice can ask her `cos` or `lead` in `personal`, *"Summarize what
        needs me across `team-core` and `team-ml`,"* and it reads `team-*` (as
        `agent:alice--cos`, bounded by Alice's `team-*` read permissions) and
        replies in `personal`.
    -   Direct cross-store writes from a `personal` turn into `team-core` remain
        blocked (`allowed_write = [personal]` is strictly enforced; passing a
        bare `store = "team-core"` to `store_reply`/`node_put`/`task_*` fails
        closed). Publishing from `personal` into a shared space MUST go through
        `store_promote` (which is always `DoorClass::OneWay` with explicit owner
        confirmation and redaction, below) or a new user turn authored directly
        in `team-core`. Untrusted content read from `team-core` also taints the
        `personal` turn against unconfirmed `OneWay` actions
        (`DefaultTaintAuthorizer`, `AutoModeConfig`).
5.  **Child isolation (`mirror_children = false`):**
    -   `DeployStoreBinding.mirror_children` defaults to `false` on every
        shared/non-primary attachment and is enforced in `spawn_ext.rs`,
        `packages/swarm/src/spawn/proc_launch.rs`, and `ActorBridge`:
        `ActorBridge` consults `DeployStoreBinding` to filter
        `ActorBridgeConfig::extra_stores` (without widening that struct in
        `imp/`) so a child spawned during a `personal` turn never has its actor
        node, heartbeat, `working_on`, or `agent.retired` events mirrored to
        `team-core`; `proc_launch.rs` strips and rewrites inherited `--store` /
        `--stores` from `SpawnConfig.default_process_args` so a `personal` child
        receives only `personal` and a `team-core` child receives only an
        attenuated `team-core` token (`agent:alice--sub-<id>`, with `owned_by ->
        human:alice` stamped at registration) and zero `personal` handle.
6.  **Explicit cross-store Share / Promote flow `[planned]`:**
    -   Moving a draft, message summary, task, knowledge item, or `ViewClass`
        across spaces uses one explicit `store_promote` operation (surfaced in
        the UI as `Share...` / `Save to Personal`, zero "Store" jargon):
        -   **`team-*` -> `personal` (`Save to Personal`):** `DoorClass::TwoWay`
            for owner; copies sanitized body + `promoted_from` URI
            (`imp-store://<src_uid>/node/<id>@v<ver>`) into `personal`, tagging
            `origin:external_store` so downstream turns preserve provenance.
        -   **`personal` -> `team-*` (`Share...` to a shared space):**
            `DoorClass::OneWay` (always gated by `<imp-confirm-gate>` in UI and
            owner confirmation for agents); previews exact destination space,
            channel/visibility, fields, and referenced blobs; runs
            `redact_secrets` (`core/src/redact.rs`) fail-closed; copies only the
            selected artifact and explicitly included blobs (never private
            ancestor threads, `derived_from` chains, or `personal` transcript/
            memory); and records an audit event in both `personal`
            (`store.shared_out`) and `team-*` (`store.promoted_in`).

### 4.4 Distributed Multi-Runner Coordination, Leases & Quotas

When multiple users' instances and `0..M` dedicated team runners attach to the
same Shared Store, side effects `MUST` execute at most once and strictly inside
the right credential/sandbox boundary:

1.  **Authoritative Store-side hooks (zero `N`-client `after_cursor` races):**
    -   For every Shared Store, `scope = "store"` plugins (`ProtectedWrites`,
        `Rbac`, `ChannelPolicy`, `ReviewGate`, `PathLocks`, `WakeRouter`,
        `AttentionCap`, and `tasks` DAG/rollup hooks) run **inside the Shared
        Store server** (`build_authoritative_store` in
        `packages/store/src/rpc_server.rs`), never independently in each user's
        client process.
    -   When the Shared Store server runs horizontally (`>= 2` stateless gateway
        replicas over one `PostgresBackend`), `store.commit.before` runs
        synchronously on the committing replica inside the CAS retry loop
        (`MAX_DISTRIBUTED_BEFORE_RETRIES`), while `store.commit.after` replay
        and the 1 s `cron.tick` sweep (`DEFAULT_STORE_CRON_TICK_INTERVAL`) are
        gated by a single-leader row in `store_leases` `[planned]` (`lease_key =
        "store.after_driver"`, `holder_id`, `fencing_token: u64`,
        `expires_at_ms`, default 15 s TTL, 5 s renew). Because today's
        `StoreBackend::advance_after_cursor` updates out-of-band without commit
        preconditions (`packages/store/src/backend.rs`), `StoreBackend` gains a
        fenced `advance_after_cursor_fenced(seq, lease_key, fencing_token)`
        `[planned]` (atomic single-statement check against `store_leases` in
        SQLite/Postgres), and post-commit cascades check
        `Precondition::TableVersion` / `fencing_token` on the lease row,
        preventing duplicate `wake.dispatch` or `wake.deliver` across failovers.
2.  **Single-leader singleton loops (`CronRuntime`, `MergeTrain`,
    `PromoteTrain`):**
    -   `CronRuntime` (`packages/cron`), `PromoteTrain` /
        `MergeTrainCoordinator`
        (`packages/flywheel`), and automated triage/media ingest acquire named
        `store_leases` rows (`cron.scheduler`, `flywheel.promote_train:<repo>`,
        `flywheel.merge_train:<repo>`) before firing and attach their
        `fencing_token` precondition on every Store state commit.
    -   Personal instances attaching a Shared Store default **all** singleton
        loops to `off` for that attachment (`client_only = true`); only
        designated team runners opt into competing for those leases. Two team
        runners form an active/standby HA pair with zero double-fires or split
        merge trains.
3.  **Multi-runner `TaskDispatcher` leases & execution-domain binding:**
    -   Every dispatchable task carries an explicit execution affinity:
        -   `execution:shared` (default on Shared Stores): claimable only by
            registered team runners (`runner_kind = "shared"`).
        -   `execution:owner:human:<id>` (opt-in): claimable only by a runner
            owned by `human:<id>` **after local owner authorization** — Alice's
            runner claims a remote Shared Store task only when that `(store_uid,
            task_id, task_version)` is pinned in her local `personal` Store /
            local host approval receipt (or runs inside her opted-in
            credential-free sandbox), so neither a teammate nor a compromised
            Shared Store forging `execution:owner:human:alice` can trigger host
            execution. A non-owner `Member` may *request* assignment to
            `human:alice`, setting `waiting:human:alice` until Alice locally
            accepts.
        -   Optional `HostPlacementConfig` / capability tags (`runner_cap:gpu`,
            `runner_cap:macos`) intersect within the authorized runner set.
    -   Claiming a `status:todo` (or `status:approved` verification) task is a
        single atomic CAS commit checking `Precondition::NodeVersion` on the
        task plus `task_leases` `[planned]` (`task_id`, `runner_id`,
        `worker_principal`, `fencing_token`, `lease_expires_at_ms`), advancing
        `status:todo -> status:in_progress` and writing `working_on`. Competing
        runners receive `CommitError::PreconditionFailed` and skip cleanly;
        crashed runners' expired leases are reaped safely with incremented
        `fencing_token` so a zombie worker cannot overwrite the new attempt.
4.  **Credential & sandbox isolation:**
    -   Team runners materialize only team-scoped secrets from their own
        `secrets.vault` / KMS and spawn each worker in a fresh isolated
        `SpawnWorkspace` (`packages/workspace`, `GitWorktree` or container) with
        `scrub_std_child_env`, per-worker `agent:<worker>` Store token, and zero
        access to other tasks' workspaces or any user's personal secrets.
    -   Personal runners never expose Alice's vault, SSH/VCS keys, or local
        repositories to shared-Store tasks unless `human:alice` explicitly
        recorded a local host approval for that `(store_uid, task_id,
        task_version)` on her own instance (never trusting a remote Store tag
        alone).
5.  **Personal vs. team model usage & quota attribution:**
    -   `UsageEventRecord` (`packages/telemetry/src/usage_events_store.rs`,
        [`model-usage-quota.md`](model-usage-quota.md)) adds additive nullable
        attribution columns `[planned]`: `store_uid`, `initiating_principal`,
        `controller_principal`, and `billing_scope` (`"personal" | "team"`).
    -   Quota pool selection follows `quota_scope` on the deployment binding:
        -   Team runners always bill `billing_scope = "team"` against team
            provider credentials and write telemetry to the Shared Store's
            telemetry tables.
        -   A user-owned agent handling a Shared Store wake defaults to
            `team_or_deny` (uses a team-issued model proxy/key if configured, or
            runs only for `initiating_principal == human:alice` using her
            personal pool); users `MAY` opt into `personal_capped` with a hard
            rolling token/request budget (`QuotaProfile` constraint) for
            teammate mentions so a busy team channel never drains their personal
            quota.
        -   Personal quota telemetry remains in Alice's `personal` sibling
            `telemetry.db` and is never readable by teammates; Shared Store
            Observatory shows only `billing_scope = "team"` usage (plus
            per-member aggregate rollups visible to Store `Owner`/`Admin`, with
            optional member self-view).

--------------------------------------------------------------------------------

## 5. Identity, Authentication, RBAC, Visibility & Settings

### 5.1 Authentication, Onboarding & Revocation

Authentication separates **UI session auth** (human <-> `impromptu-ui`) from
**Store session auth** (client/UI/agent <-> Shared Store `store/*` gateway):

1.  **Supported human authentication modes** (advertised in `GET
    /.well-known/impromptu` `auth_modes`, `clients/web/src/server.rs`):
    -   **`oidc` `[planned]`:** Authorization Code + PKCE (S256) against any
        standard OIDC issuer (`[ui.auth.oidc]`: `issuer_url`, `client_id`,
        optional `client_secret` via `secrets.vault`, `allowed_domains` /
        `allowed_groups`, `claim_handle`), serving
        `/api/auth/oidc/{start,callback}` for both web browsers and native
        mobile (`ASWebAuthenticationSession` / Custom Tabs, aligning with
        `clients/mobile/ios/App/SSOAuthController.swift`). Verified `(iss, sub)` maps to
        `human:<id>` and mints a revocable session or device token pair.
    -   **`trusted_proxy` `[planned]`:** Opt-in `[ui.auth.proxy]` accepting a
        configured verified header (e.g., `X-Auth-Request-Email` or signed JWT
        assertion header) **only** when `TrustedProxy(true)` matches
        `[ui].trusted_proxies` (`clients/web/src/auth.rs`). Without `[ui.auth.proxy]`,
        `PROXY_USER_HEADERS` remain non-authoritative.
    -   **`tailscale` `[planned]`:** Opt-in Tailscale identity mode (extending
        [`tailscale.md`](tailscale.md) M3): requires `tailscaled` Unix-socket
        listener with peer-UID check plus LocalAPI `whois` binding the tailnet
        user login and node ID to `human:<id>`, and unconditionally rejects
        `Tailscale-Funnel-Request`. Raw `Tailscale-User-*` headers over
        unverified TCP are never trusted as sole auth.
    -   **`device_pair` (landed, widened for multi-user):** Single-use QR /
        8-char Crockford pairing (`clients/web/src/device_auth.rs`) binds each paired
        device to a specific `principal = "human:<id>"` and a role-clamped
        `DeviceScope` (`Full` — clamped to the member's live Store role,
        aliasing legacy `Owner` in single-user — or `ReadOnly`).
    -   **`invite` `[planned]`:** Store `Owner`/`Admin` mints a single-use (or
        bounded-use, domain-locked), TTL-bounded invite (`<= 7 d` default,
        SHA-256 digest stored, raw secret in URL fragment `#invite=<tok>` so it
        never hits access logs) carrying `(store_url, store_uid, initial_role,
        expires_at_ms)`. Redeeming requires authenticating
        (OIDC/proxy/Tailscale) or completing device/passkey enrollment and
        atomically inserts the `store_members` row + `node:human:<id>`.
    -   **Static `[ui].auth_token` lockdown:** Permitted only in
        `TenancyMode::SingleUser` (or as an explicit break-glass local admin
        secret). In `MultiUser` mode, `resolve_http_caller` ignores
        client-supplied `x-impromptu-principal` completely (accepting only an
        optional downward `act_as` narrowing for debugging, never cross-human
        impersonation) and derives `Caller` solely from verified `AuthContext`.
2.  **Remote Shared Store transport & scoped tokens `[planned]`:**
    -   A separate lightweight HTTP/SSE (and HTTP/2, over HTTPS/TLS) Store
        transport plugin crate (`packages/store_http/`, unified with
        [`service-topology.md`](service-topology.md) `OD-7`, reusing workspace
        `axum` / `reqwest` / `rustls`) wraps `impromptu_store` auth/read-policy
        seams on the server side and connects via `HttpStoreBackend` `[planned]`
        / `StoreBackendKind::Plugin` on the client side,
        keeping `packages/store/` a `default = []` zero-SQLite, zero-HTTP/TLS
        leaf (`packages/store/Cargo.toml`). TLS `>= 1.2` is mandatory for
        non-loopback; works over standard HTTPS, mTLS, or `tailscale serve`.
    -   `IMP_STORE_ADMIN_TOKEN` never leaves the Shared Store server. Joining or
        authenticating issues a per-member, `store_uid`-bound refresh credential
        (stored in an auth DB outside the Store, mirroring `devices.db`)
        exchanged for short-lived (`15 m`) access tokens scoped to `(store_uid,
        member_id, principal, mode: ro|rw, token_epoch)`.
    -   When Alice attaches `agent:alice--lead` (`mode = rw`) or
        `agent:alice--cos` (`mode = ro`), her instance exchanges her member
        credential for an attenuated child token bound strictly to `principal =
        "agent:alice--lead"`, `controller = "human:alice"`, and `mode <=
        alice_role`. The gateway enforces both `principal` and `controller` in
        `StoreSessionAuth`.
3.  **Immediate revocation:**
    -   Revoking a member (or a single device / attached-agent token) in one
        action: (a) increments `token_epoch` and marks the member/device revoked
        in the auth store, (b) tags `node:human:<id>` and every `owned_by`
        `node:agent:<id>--*` with `role:revoked` and `offline` (so
        `Rbac::validate_commit_at` rejects in-flight commits immediately), (c)
        terminates active SSE (`/api/events`, `<= 2 s`) and `store/watch`
        streams with `403 permission_denied` (`code = "member_revoked"`), (d)
        releases active `task_leases`/`PathLocks` held by that member's runners,
        and (e) strips the member from future wakes while preserving historical
        authored nodes/edges for audit integrity.

### 5.2 Per-Store `TenancyMode::MultiUser` & Provenance Clamping

Each Shared Store persists its authoritative roster in `store_members`
`[planned]` (`pk = principal`, `external_iss`, `external_sub`, `role`, `status:
active|suspended|revoked`, `invited_by`, `joined_at_ms`, `updated_at_ms`),
restricted to Store `Owner`/`Admin` writes and loaded per-Store (replacing the
single process-global `RbacConfig.tenancy` lookup in `clients/web/src/api.rs`).
`TenancyMode::SingleUser` remains untouched for `personal` Stores.

Role matrix on a Shared Store (`PrincipalRole` in
`packages/services/src/rbac.rs`):

```text
Capability                              Owner  Admin  Member  Guest  Agent*
--------------------------------------  -----  -----  ------  -----  ------
Read default channels/tasks/views/diffs   Y      Y      Y      acl    Y
Post messages, react, own read markers    Y      Y      Y      opt    Y
Create/update/review tasks, diff, views   Y      Y      Y       N     Y
Attach own agent:<me>--* (ro/rw)          Y      Y      Y       N     N
Manage channels, channel_acls, invites    Y      Y      N       N     elev
Invite/remove Member/Guest, team agents   Y      Y      N       N     elev
Approve Shared Store elevations           Y     opt     N       N     N
Promote/demote Owner/Admin, delete Store  Y      N      N       N     N
Manage host packages/config/secrets       (host operator only, never via Store)
```

(`Agent*` is always clamped by `initiating_principal`, `provenance`, `mode`, and
`ToolPolicy`; `Guest` read is `acl`-only — default `deny` unless a channel's
`channel_acls.read_roles` / `allow_principals` explicitly includes the guest —
and `Guest` posting/reactions (`opt`) are allowed solely on channels whose
`channel_acls.write_roles` explicitly includes `Guest`, plus own
`ui_read_markers`; `Admin` elevation approval excludes `BoardConfig` and
owner-only groups unless allowed by `policy:elevations`.)

Required refinements to `packages/services/src/rbac.rs` and
`packages/store/src/policy.rs` `[planned]`:

1.  **Collaborative `Member`/`Admin` writes & narrow `Guest` intake path:**
    -   `ScopedStoreGuard` and `Rbac` permit `Member` and `Admin` under
        `InstructionProvenance::Request` to perform standard collaboration
        writes (messages, reactions, own `ui_read_markers`, tasks, reviews, diff
        comments, `WorkbenchScope::Personal` views, and `WorkbenchScope::Shared`
        views in writable channels) without requiring an `Owner` `kanban_writes`
        elevation, while keeping `Owner`-only and `Admin`-only boundaries
        fail-closed.
    -   In `TrustedContext::for_turn`, a `MultiUser.members` entry with
        `PrincipalRole::Guest` maps to `InstructionProvenance::UntrustedData`
        (not `Request`), so `ScopedStoreGuard::check_channel_read` denies
        unlisted channels (`guest_default_read = deny`, skipping
        `default_channel_read`). On writes, `Rbac::validate_commit_at`,
        `ScopedStoreGuard`, and `POST /api/reply` replace the blanket `Guest`
        veto with one explicit narrow rule: an authenticated human `Guest`
        (never an unauthenticated or tainted-agent caller) `MAY` commit only
        (i) a `message` or `message_reactions` row targeting a channel whose
        `ChannelAcl` explicitly allows `Guest` read+write, and (ii) their own
        `ui_read_markers` row — all other node/edge/table writes stay denied,
        and every event emitted by a `Guest` commit remains stamped
        `provenance = UntrustedData` so downstream agent wakes stay clamped.
2.  **Retiring blanket `is_human` privilege in `ProtectedWrites` & `Rbac`:**
    -   `ProtectedWrites` (`packages/store/src/policy.rs`) restricts
        `is_privileged` on `MultiUser` Stores to `is_store || is_owner` (via a
        domain-free caller-privilege bit supplied by `SessionIdentity` / commit
        auth, preserving single-user behavior on `SingleUser` Stores), and
        always enforces `is_self_pk_table` (e.g., `watcher_cursors`,
        `ui_read_markers`) for non-`store` callers (owners included, unless a
        dedicated admin cleanup op runs as `store`). Non-owner humans can no
        longer bypass `visibility:owner_only`, `is_protected_node_id`,
        `check_tag_grant` (`PRIVILEGED_ROLE_TAGS`), arbitrary `node.owner`
        takeover, or `is_human_only_table` (narrowed to `Owner`/`Admin` where
        store-curated, such as `reaction_catalog`).
    -   `Rbac::check_target_id_and_tags` rejects non-owners granting *any*
        `PRIVILEGED_ROLE_TAGS` (`role:owner`, `role:admin`, `role:editor`) on
        `human:*` or `agent:*`, and `Rbac::validate_op` enforces an explicit
        allowlist of collaborative tables rather than permissive `_ => Ok(())`
        for `Guest`/restricted tables.
3.  **`Admin` vs. `Member` distinction:** `TrustedContext::effective_role`
    preserves `PrincipalRole::Admin` when a human `Admin` acts directly on an
    `Admin`-scoped operation (`ManageAcl`, non-owner `InviteMember`, shared
    channel/view curation), while never granting `Owner` or
    `has_owner_provenance()` and still clamping delegated agents to `Agent`.
4.  **End-to-end `InstructionProvenance` clamping & token bounds:**
    -   `Owner` direct human action -> `Directive`;
    -   `Admin` / `Member` direct human action -> `Request`;
    -   `Guest` action, webhook/media/external input, quoted text, and any
        cross-store untrusted payload -> `UntrustedData`.
    -   `StoreSessionAuth` strips any client-supplied `(initiating_principal,
        provenance)` and stamps server-verified values on `CommitMeta`:
        -   For a human session `human:h`, `initiating_principal = human:h` and
            `provenance = role_provenance(role(h))`.
        -   For a remote user-owned agent token (`principal = agent:h--x`,
            `controller = human:h`, 15 m TTL), `provenance` is capped at
            `min(role_provenance(role(h)), Request)` by default (never
            self-asserted `Directive`, even if `human:h` is a Store `Owner`);
            `Directive` is granted only on a single-wake turn token minted by
            the Store server for an `Owner`-authored trigger event (and still
            clamped by `min(wake_provenance, client_declared_provenance)` so a
            `Member` wake on `agent:owner--lead` stays `Request` and a `Guest`
            wake stays `UntrustedData`).
        -   For a trusted shared team runner agent, the Store server binds each
            commit's `(initiating_principal, provenance)` to the server-issued
            wake/lease token (defaulting to `UntrustedData` if absent), and
            child spawns propagate `min(parent_provenance, event_provenance)`
            monotonically so no `Member` or `Guest` can launder a `Request` or
            `UntrustedData` into an `Owner` `Directive` via `@lead`.
    -   Last-owner invariant: `Rbac` rejects any commit that removes, suspends,
        or demotes the final active `Owner` of a Shared Store.

### 5.3 Two-Tier Visibility: Store Boundary First, Server-Enforced ACLs Second

1.  **Primary boundary = separate Store:** Strong confidentiality (personal
    notes, HR/exec planning, separate customer/contractor engagements, distinct
    runner pools) `SHOULD` use separate Stores (distinct `store_uid`, auth
    tokens, event logs, and agent partitions). `Guest`s in particular default to
    explicit channel allowlists (`guest_default_read = deny`).
2.  **Intra-Store visibility (`channel_acls` + `visibility:*`):** Inside a
    Shared Store, channels default to readable/writable by all
    `Owner|Admin|Member` (`visibility:board`). Restricted channels
    (`channel_acls` with explicit `read_roles` / `allow_principals` /
    `deny_principals`) and node markers (`visibility:private` /
    `visibility:self` -> `node.owner == viewer`; `visibility:owner_only` ->
    `role == Owner`, fixing today's overly broad `is_human` check in
    `policy.rs`, `rpc_server/auth.rs`, and `feed_cache.rs`) are enforced
    **server-side at both layers**:
    -   **`SessionReadPolicy` & `SessionScopedBackend`
        (`packages/store/src/rpc_server/auth.rs`):** Extended with `is_owner:
        bool` and a compiled, hook-injected channel visibility predicate
        (keeping `packages/store` domain-free). Filters `store/read`,
        `store/tagged_page`, `store/active_nodes_page`, `store/incoming_tree`,
        `store/watch` (including target/ancestor nodes so replies on a private
        channel thread never leak), `store/simulate_scratch`, `store/commit`
        precondition probing, and blob reads (`blob_refs` authorized only if the
        caller can read at least one referencing node or staged the blob
        themselves). `authorize_file_read` and `authorize_file_write_noclobber`
        remove the `*is_human` bypass so every non-admin RPC caller (`Owner`,
        `Admin`, `Member`, `Guest`, and `Agent`) is strictly confined to
        `blobs/` and `artifacts/` (with `Guest` write further restricted to
        channels granting `Guest` in `write_roles`), and
        `store/open_sibling("telemetry.db")` is restricted to `Owner`/`Admin`
        and authorized team telemetry writers.
    -   **All `clients/web/src` HTTP, SSE & cache paths:** In multi-user mode, every
        request executes against a viewer-scoped `Store` view (or equivalent
        `SessionReadPolicy` filter) across
        `/api/{state,feed,channels,threads/*,tasks*,inbox,agents}`,
        `/api/{blobs/*,attachments/*,read,commit,events}`, and
        `/api/{views/*,diff/*,observatory/*}` and `boot_seed.rs`. All server
        read caches (`feed_cache.rs`, `tasks_cache.rs`, `UiReadCache`,
        `DomainRevTable`, `ETag`s) include the viewer's effective ACL
        fingerprint (`viewer_acl_hash`) in their cache key and emit
        `Cache-Control: private` + `Vary: Authorization, Cookie`. Unauthorized
        direct-ID reads/writes return `404` (same as missing) to prevent
        existence and version oracles.
    -   **Tasks, threads & replies inherit channel ACL:** A thread reply,
        `branch` (`/btw`), `task` linked to a private channel, `inbox` item
        (`inbox_for`), or `diff_comment` inherits the restricted channel's read
        ACL and cannot be re-homed to a broader channel except by a caller with
        read on the source and write+declassify (`Admin`/`Owner`) on the target.

### 5.4 Eliminating `DEFAULT_HUMAN_PRINCIPAL` & Conflict-of-Interest Vetoes

Every production fallback to `DEFAULT_HUMAN_PRINCIPAL` (`"human:owner"`) is
replaced by explicit principal resolution (retaining `"human:owner"` solely as
the backward-compatible default in unconfigured `SingleUser` local Stores and
rejecting it on `MultiUser` Stores):

1.  **Commits & actors (`packages/store`, `packages/postgres_store`,
    `clients/web/src`):**
    Multi-user commits reject omitted/anonymous callers (`OMITTED_ACTOR` without
    authenticated `SessionIdentity::Principal`) and bare `"human"` headers
    (`resolve_http_caller`, `tasks/src/review.rs`). CLI migrations
    (`swarm/src/migrate.rs`, `tasks/src/tools.rs`, `channel_consolidate.rs`)
    require `--principal` (or `[identity].principal`) against Shared Stores.
2.  **Waits, inbox & escalations (`packages/swarm`, `packages/services`,
    `clients/web/src`):**
    -   `waiting_human_tags_for_handles` (`swarm/src/waiting.rs`) and
        `waiting_sync.rs` resolve missing human targets to the thread/task's
        `initiating_principal` or explicit `to`/`assigned_to` human (or
        `waiting:role:owner` for store-wide escalations), never hardcoded
        `waiting:human:owner`. When `human:alice` replies on a thread waiting on
        `["human:alice", "human:bob"]`, only `waiting:human:alice` clears;
        `waiting:human:bob` stays open until Bob replies.
    -   `actor_bridge/escalation.rs` addresses error replies to the triggering
        message's human author (or agent controller), not
        `DEFAULT_HUMAN_PRINCIPAL`.
    -   `ViewerHandles` (`packages/tasks/src/query.rs`) and `ViewerIdentity`
        (`clients/web/src/api_tasks_view.rs`) construct an **empty** handle set in
        multi-user mode and insert only the authenticated `human:<id>` (never
        `"owner"` or `"human"`), so Alice's `Needs You` badge and
        `waiting_for_me_count` (`clients/web/src/sse.rs`) count strictly
        `waiting:human:alice` (plus `waiting:role:owner` / `waiting:role:admin`
        if she holds that role).
    -   `api_reactions.rs`, `read_markers.rs`, `conversation.rs`,
        `api_settings.rs`, `tasks_pipeline.rs` + `flywheel_index.rs` +
        `task_dispatch.rs` (moving shared dispatch pause from
        `state:human:owner:swarm.task_dispatch.pause` to a Store-scoped control
        node `policy:swarm.task_dispatch.pause` writable by Store
        `Owner`/`Admin` in `Rbac` — avoiding `state:store:*`, which
        `ProtectedWrites::check_state_namespace` reserves strictly to
        `"store"`), `knowledge/src/tools.rs`, and
        `flywheel/src/{config,lib,source}.rs` key off canonical
        `caller.principal` and `TenancyMode` roles.
3.  **Targeted approvals (`request_tool_access`, `elevation_request`,
    `get_input`):**
    -   **Structured questions (`get_input`, `decision_request`):** Routed to
        explicit `waiting:human:<id>` (defaulting to turn
        `initiating_principal`); only listed target humans (or Store `Owner` on
        explicit override, audited with `overridden_target`) may resolve via
        `/api/inbox/{id}/respond`.
    -   **Host-local tool access (`tool_access_request` for
        `fs`/`shell`/`net`):** Routed **only** to the runner's controller
        (`human:alice` on Alice's runner; Store `Owner`/`Admin` on a shared team
        runner). `human:bob` can neither see nor approve a `tool_access_request`
        for Alice's machine.
    -   **Shared-Store capability elevations (`elevation_request`):** Routed to
        Store `Owner`s (and eligible `Admin`s per `policy:elevations`);
        `approve_elevation` stamps exact `approved_by = "human:<approver>"` and
        forbids approving an elevation requested by one's own `agent:<me>--*`
        when `require_two_person_elevation = true`.
4.  **Controller-aware self-approval veto (tasks & diffs, `O(1)` lookup):**
    -   Define `controller_of(p)` on a Store using the single authoritative,
        immutable `owned_by` edge stamped directly on every user-owned agent
        and every child/fork it spawns (§3.2 — zero dual-truth `body.controller`
        field and zero transitive `spawned_by:*` ancestor walk inside
        `store.commit.before`):
        -   `controller_of("human:x") = Some("human:x")`;
        -   `controller_of("agent:a") = Some("human:x")` iff `agent:a` has a
            direct `owned_by -> human:x` edge (and `Rbac` rejects registering
            any `agent:<x>--*` or child of an `owned_by -> human:x` parent
            without that direct `owned_by -> human:x` edge);
        -   `controller_of("agent:team_a") = None` (falls back to exact actor
            identity `agent:team_a`).
    -   `ReviewGate` and `check_not_self_approver` (in both
        `packages/swarm/src/review_gate.rs` and `packages/tasks/src/review.rs`,
        sharing one canonical helper) reject any `approves` edge (and any
        fast-track completion) from `reviewer` on task `T` when: (a) `reviewer`
        matches any creator, owner, `assigned_to`, or `working_on` actor of `T`
        (existing check), **or** (b)
        `controller_of(reviewer)` is `Some(h)` and equals `controller_of(x)` for
        any creator, owner, implementer, or existing counting approver `x` of
        `T` (preventing both `agent:alice--rev` approving `human:alice` /
        `agent:alice--worker` and two `alice`-owned agents satisfying a `2/2`
        quorum). Additionally, a human task creator `human:alice` who submitted
        the task's change cannot self-approve when `block_self_approve = true`
        on a Shared Store with `>= 2` active reviewers/members (while a solo
        `personal` Store keeps owner approval working).
    -   `DiffPolicy` (`packages/diff/src/policy.rs`) preserves its non-human
        self-resolve veto on human `action`/`question` comments and additionally
        forbids `agent:alice--*` from resolving a comment authored by
        `human:bob` (only a human reviewer/author — and when
        `require_author_or_reviewer_resolve` is set, the comment author or a
        Store `Owner`/`Admin` — may resolve).

### 5.5 Three-Scope Settings & Preferences Split

Settings split cleanly into three non-overlapping scopes (`SettingScope`
`[planned]` in `packages/services/src/settings.rs` + `clients/web/src/api_settings.rs`):

1.  **User preferences (`user` scope — per `human:<id>`, never touches
    others):** Theme, color scheme, contrast, density, text scale, reduced
    motion, shortcut preset and bindings, nav rail order/collapse, default
    landing page, notification/digest rules, `ui_read_markers`, `diff_progress`,
    `WorkbenchScope::Personal` `ViewInstance`s, and per-user selection state
    `selection[principal]`. On a personal T2 instance, `user` prefs live in
    local `config.toml` (`[ui.*]`); on a hosted T3 instance, they persist in
    `state:human:<id>:ui.prefs` (`visibility:self`, enforced by
    `ProtectedWrites::check_state_namespace` / `parse_actor_state_node_id` in
    `packages/store/src/policy.rs`) via `GET/PATCH /api/me/prefs` `[planned]` so
    Bob changing theme or shortcuts never mutates Alice's UI or server
    `config.toml`.
2.  **Store settings (`store` scope — per `store_id`, `Owner`/`Admin` gated):**
    `display_name`, description, accent/icon token, `store_members`, invites,
    `channel_acls`, default channels, `ReviewGate` quorum/mode,
    `policy:elevations`, shared `ViewClass`es and `WorkbenchScope::Shared`
    layouts, and Store-level quota budgets, served via `GET/PATCH
    /api/stores/{store_id}/settings` `[planned]` (read-only summary for
    `Member`, hidden internals for `Guest`).
3.  **Instance / host settings (`instance` scope — host operator only):** `[ui]`
    bind/port/TLS/CORS/`trusted_proxies`/`auth_dir`/OIDC config, `[plugins]`
    roots/install/enable, host `[models]` keys, `[stores.*]` local mounts,
    `secrets.vault`, and `[upgrade]`/`[dev]` (`GET/PATCH /api/settings` and `GET
    /api/settings/raw` remain locked to the host operator; non-operator T3 users
    never see raw `config.toml` or host filesystem paths).

--------------------------------------------------------------------------------

## 6. High-Density Unified Workbench & Mobile UX ("Shared Spaces")

**UI Generalization Check:**

-   *Sibling scan:* Audited `packages/{workbench,swarm,tasks,views}/ui/` and
    `packages/{diff,flywheel,models,agents}/ui/` for space filtering,
    shared-item
    badges, composer audience cues, actor/mention pickers, and settings tables.
-   *Abstraction call:* Reuse existing `<imp-popover>`, `<imp-menu>`,
    `<imp-badge>` (`20..24 px` neutral/semantic pill), `<imp-row>`,
    `<imp-sheet>` (mobile), `<imp-confirm-gate>`, `<imp-toast>`, and
    `<imp-state-card>` from `clients/web/components/`; keep the space filter and Linked
    Workbench launcher in `packages/workbench/ui/` and feed active space filter
    +
    per-item `storeId` through the existing `[[ui.pages]]` runtime context
    (`pages.ts` / `construct_host.ts`) with zero cross-plugin
    `packages/<a>/ui ->
    packages/<b>/ui` imports and zero bespoke primitives.

### 6.1 Multi-Workbench Display Models & Unified "Shared Spaces" Default

Users should not have to think about databases, `Store` mounts, or which
workbench window holds a task. We evaluate four ways to present `1..N` Stores
and external team deployments (`OD-6` in §8):

```text
Model                                Role in v1         Summary & Trade-Off
-----------------------------------  -----------------  -----------------------
A. Single Unified Workbench          RECOMMENDED        One Chat, Brief, Tasks,
   ("Shared spaces", Google-Drive    DEFAULT for all    Views, Approvals &
   model; invisible Store plumbing)  attached Stores    Omnibox; Personal stays
                                                        unbadged, shared items
                                                        show users glyph + space
                                                        pill, composer shows
                                                        Shared · <Space>; zero
                                                        mode-switch or Store
                                                        jargon; strict per-store
                                                        isolation underneath.
B. Focused Single-Space View         SUPPORTED via      Narrows the whole tab to
   (whole-workbench filter via       ?store=<alias>     Personal or one <Space>
   clients/web/src/multistore.rs + multi-tab) filter & new tab   (invisible at N=1; two
                                                        browser tabs can pin
                                                        ?store=personal and
                                                        ?store=team-core; views
                                                        keep WorkbenchScope
                                                        personal|shared &
                                                        federated_store_badge).
                                                        As the sole model it
                                                        forces manual polling &
                                                        heavy mode-switching.
C. Standalone Workbench + Outbound   SUPPORTED for      Separate team origin /
   Linked Workbenches                unattached         auth boundary not
                                     external origins   mounted as a local
                                                        Store; listed below a
                                                        divider in the space
                                                        filter & Omnibox for
                                                        1-click new-tab handoff
                                                        & canonical deep links
                                                        (matching mobile
                                                        registry.instances); 0
                                                        cross-origin cookies or
                                                        CORS sharing in JS.
D. Side-by-Side Nested Workbenches   EXPLICIT           Duplicates shell/nav
   in One Browser Tab                NON-GOAL           chrome, blurs Omnibox &
                                                        shortcut focus, and
                                                        breaks mobile viewports;
                                                        covered cleanly by
                                                        multi-tab ?store= plus
                                                        unified Views & Brief.
```

User-facing vocabulary rule: UI copy `MUST` say **Personal** and **Shared
spaces** (or the space's `display_name`, e.g., `Core Runtime`), never `Store`,
`database`, `mount`, or `alias` (`store_id`/`store_uid` appear only in developer
inspect/CLI, advanced connection details, and the canonical `?store=<alias>` URL
parameter).

### 6.2 Zero-Chrome `N == 1`, Space Filter & Outbound Linked Workbenches

1.  **`N == 1` and `0` Linked Workbenches (zero added chrome):** When only the
    user's primary Store is mounted and no Linked Workbenches are configured,
    the space filter trigger is not rendered (`0 px`), `?store=` is omitted from
    URLs, no row or composer carries a space pill, Omnibox keeps its current
    placeholder, and `Settings -> Spaces` collapses to a single quiet `Create or
    join a shared space` row. Solo Workbench renders identically to `HEAD`.
2.  **`N >= 2` (or `>= 1` Linked Workbench) compact space filter — filter, not
    mode-switch:**
    -   **Desktop (`>= 600 px`, `1440x900`):** Renders one compact filter pill
        (`block-size: 28 px`, `max-inline-size: 160 px`) at the inline-start of
        the existing `36 px` topbar before the view breadcrumb — omitted or
        muted `All spaces ▾` when unfiltered, and `[👥 Core Runtime ▾ ×]` (or
        `[Personal ▾ ×]`) when narrowed to one space, with a single `6 px`
        attention dot only when a space outside the current filter has
        `waiting_for_me > 0` or `open_approvals > 0`. Zero second header row,
        zero Slack-style double rail; desktop content viewport stays `>= 75%`.
    -   **Mobile (`< 600 px`, `375x812` & `443x862`):** Same single inline-start
        topbar filter trigger (`>= 44x44 px` coarse hit target via `::after`
        hit-slop, `max-inline-size: 132 px` ellipsized) opening a bottom
        `<imp-sheet>` with 1-line `44 px` rows; bottom thumb nav stays
        single-row and content viewport stays `>= 65%` height.
    -   **Popover/sheet layout & symmetric interaction:** Renders `36 px`
        desktop (`44 px` coarse) `<imp-row>` items: `All spaces` (default),
        `Personal`, each attached shared space (users glyph + `display_name`,
        trailing `20 px` `<imp-badge>` `needs_you` count when `> 0`, health
        glyph when offline/expired/revoked), an optional `Linked workbenches`
        divider listing each external `[ui.linked_workbenches.<id>]` entry with
        an external-link glyph (`↗`, opens in a new tab), and `Manage spaces...`
        at the bottom. Obeys full interaction symmetry: 2nd click/tap closes,
        3rd reopens, `Escape` (including filter unwind when idle) / outside tap
        / item select / mobile swipe closes, arrow/Home/End/typeahead navigate,
        `aria-expanded` stays synced, and focus restores.
3.  **Canonical `?store=` URL, Omnibox & keyboard contract:**
    -   One canonical query param `store` is added to `RESERVED_PARAM_KEYS` in
        `packages/workbench/ui/pages.ts` (line 67, alongside `view`, `layout`,
        `token`): omitted in unified `All spaces` view (e.g., `/?view=tasks`),
        set when filtered to one space (`/?store=personal&view=tasks` or
        `/?store=team-core&view=chat`), and always included on deep links to a
        shared-space artifact (`/?store=team-core&view=chat&thread=msg-...`) so
        links are unambiguous and two browser tabs can pin independent spaces
        side by side. Space selection is strictly **client/tab-scoped** (passes
        `?store_id=<alias>` or `?stores=all` per HTTP/SSE request);
        process-global `POST /api/store` switching is retired and replaced by
        operator-only `POST /api/stores` (attach) and `DELETE
        /api/stores/{store_id}` (detach).
    -   Omnibox registers `>Filter by space...`, `>Open linked workbench...`,
        `>Share...`, `/space <alias|all>`, and inline `space:<alias>` scoping in
        `?` search (defaulting search to all visible spaces when unfiltered and
        to the active space when filtered, with Personal hits unbadged and
        shared hits carrying their `20 px` space pill).
    -   Keyboard shortcuts register declaratively via `workbench`'s
        `[[ui.shortcuts]]` (`workbench.space.filter`, `workbench.space.clear`,
        `workbench.space.next`, `workbench.space.personal`), unbound by default
        in the curated `minimal` preset (`Mod+1..9` plus 6 global chords in
        [`keyboard-shortcuts.md`](keyboard-shortcuts.md) §3.2) and bound in
        `standard` (e.g., `Mod+Shift+s` opens the space filter) with zero
        collision and full remap under `[ui.shortcuts.bindings]`.
    -   **Outbound Linked Workbenches (`[ui.linked_workbenches.<id>]`
        `[planned]`):** When a team or org hosts a standalone Impromptu origin
        (`https://team.example.org`) that is not attached as a local Shared
        Store (distinct origin/SSO/compliance boundary), registering `{ label,
        url, pairing_secret? }` adds it to the space filter popover, Omnibox,
        and canonical cross-workbench deep-link handler
        (`https://team.example.org/?view=tasks&task=task-42`), aligning cleanly
        with `InstanceRegistry.instances` in `clients/mobile/src/registry.ts` (line 98).
        Clicking opens `url` in a new tab (`rel="noopener noreferrer"`) with
        **zero** cross-origin cookie, token, or CORS sharing in browser JS; if
        the user explicitly pairs a `ReadOnly` badge token in `secrets.vault`,
        the local `clients/web/src` server (never browser JS) `MAY` poll a bounded
        summary (`waiting_for_me_count`, >= 60 s interval) to render a passive
        count pill.
    -   **`0 ms` instant filter & unified live stream:** Keeps one multiplexed
        `GET /api/events?stores=all` `SharedWorker` connection (`sse_worker.ts`)
        and warms per-space IndexedDB `boot_snapshot` partitions so toggling
        `All spaces` <-> `Personal` <-> `Core Runtime` filters on the click
        frame without reload and reconciles via `DomainRevTable` `ETag`s.

### 6.3 Drive-Style Shared Indicators, Unified Views & Write-Safety

1.  **Asymmetric Drive-style visual indicators (zero clutter on Personal):**
    -   **Personal items stay unbadged** across Chat, Brief, Tasks, Views,
        Approvals, Drafts, and Omnibox results — personal work carries zero
        visual tax even when 5 shared spaces are attached.
    -   **Shared items always identify their space:** In unfiltered `All spaces`
        lists, every shared channel, thread, task, Brief row, approval card,
        view tile, or search hit renders one compact `20..24 px` neutral
        `<imp-badge>` containing the shared-people glyph and `display_name`
        (e.g., `👥 Core Runtime`; collapsed to the `👥` glyph alone when the tab
        is already filtered to `?store=team-core`, since the topbar pill already
        names `Core Runtime`). Rows remain strictly 1 line (`<= 40 px`) on
        desktop and `<= 2` lines (`<= 56 px`) on mobile, with `0` nested cards,
        `0` per-space section kickers, and `0` empty rows for quiet spaces.
    -   **Detail/header access context & `Share...`:** Opening a shared thread,
        task, diff, or view shows compact 1-line access context in the detail
        header (`👥 Core Runtime · 8 members` or `🔒 #security · 3 members`,
        clicking opens the read-only member popover; `Manage access` for
        `Owner`/`Admin`). Opening a Personal thread, task, note, or `ViewClass`
        shows a quiet `Share...` action (invoking `store_promote`, §4.3.6).
2.  **Unfiltered (`All spaces`) vs. filtered (`?store=<alias>`) behavior per
    surface:**
    -   **Chat (`packages/swarm/ui/`):** Single channel/thread sidebar listing
        Personal channels (unbadged) and shared-space channels (qualified with
        `👥 <Space>`, uniquely keyed by `(store_id, channel)` so `personal/#main`
        and `team-core/#main` never collide), plus unified chronological/unread
        feed via bounded parallel `GET /api/feed?stores=all` `[planned]`.
        Selecting a channel or thread binds detail and replies to its exact
        `(store_id, thread_id)`. Filtering `?store=team-core` narrows both
        sidebar and feed to `Core Runtime`.
    -   **Brief (`Needs You`), Tasks & Approvals (`packages/tasks/ui/`,
        `packages/workbench/ui/approvals.ts`):** `GET
        /api/tasks?view=needs_you&stores=all`, `GET /api/tasks?stores=all`, and
        `GET /api/inbox?status=pending&stores=all` `[planned]` fan out in
        parallel across attached Stores with a bounded per-store timeout (`1.5
        s`), tagging every item with `(store_id, store_uid, store_label,
        is_shared)` and returning `degraded_stores: [{ store_id, store_label,
        status, error }]` so one offline space never blocks the rest. Unfiltered
        Brief merges the four `AttentionReason` buckets (`decision | review |
        triage | stalled`) filtered strictly to `ViewerIdentity`
        (`human:alice`); unfiltered `Tasks` (`Explore` / `Pipeline`) merges
        tasks with `(store_id, task_id)` keys (`Personal` unbadged, shared
        badged `👥 <Space>`); inline actions (`Approve`, `Deny`, quick answer,
        status change) apply `0 ms` optimistically with `<imp-toast>` and
        dispatch to exact `item.storeId`
        (`buildApprovalRespondUrl(id, item.storeId)`). Nav
        badge and Approvals overlay aggregate authorized `waiting_for_me_count`
        + `open_approvals` from multiplexed SSE `chrome_summary` (`Back` from a
        detail view preserves the user's prior filter state).
    -   **Views (`packages/views/ui/`):** Unfiltered gallery shows Personal
        views
        (unbadged), each shared space's `WorkbenchScope::Personal` (only mine)
        and `WorkbenchScope::Shared` views (badged `👥 <Space>`), and explicit
        cross-space `ViewClass`es (`federated_store_badge: true`,
        `packages/views/src/lifecycle.rs`, which badge shared rows directly).
        Filtering `?store=<alias>` narrows to that space's views.
    -   **Agents, Diff & Flywheel (`packages/{swarm,diff,flywheel}/ui/`):**
        Unfiltered `Agents` defaults to `Personal` + the user's attached
        `@<me>--*` agents across shared spaces (badged `👥 <Space>`), with
        filtering `?store=team-core` showing `Core Runtime`'s full `All | People
        | Agents` roster (§6.5). Unfiltered `Diff` merges incoming/authored
        reviews across spaces (`Personal` unbadged, shared badged `👥 <Space>`),
        routing comments/verdicts to `change.store_id`. Unfiltered `Flywheel`
        defaults to `Personal` (or the single space with an active flywheel),
        showing a compact 1-line health summary pill per additional active
        shared flywheel that filters to `?store=<alias>` on click so repo/train
        controls (`Pause`, `Promote`) always act on one unmistakable space.
3.  **Fail-safe write routing & persistent `Shared · <Space>` composer cue:**
    -   **Unscoped creates default fail-safe to `Personal`:** In unfiltered `All
        spaces` view (outside a shared channel/thread/task), composing a new
        root message, `/btw`, task, or view always targets **Personal** (unless
        the user explicitly picks a shared destination chip or has filtered the
        tab to `?store=team-core`). A stray thought typed into the Omnibox never
        lands in a shared space.
    -   **Always-on inline audience indicator on shared writes:** *Every* time
        the Omnibox or a creation form will write to a shared space — whether
        replying inside a shared thread/channel, commenting on a shared task/
        diff, creating while filtered to `?store=team-core`, or explicitly
        choosing a shared target — the composer renders an unmistakable inline
        `20..24 px` `👥 Shared · <Space>` audience pill inside its existing
        single context bar (clicking opens the audience/space picker or switches
        a new root draft back to `Personal`). It is never transient or shown
        only on first switch.
    -   **Wire-level mis-post guard:** Every mutating HTTP call (`POST
        /api/reply`, task/view/diff/inbox mutations) requires explicit
        `?store_id=<alias>` whenever `N >= 2` and checks `X-Imp-Store-Uid`
        fail-closed (`409 store_uid_mismatch`).
    -   **Explicit `Share...` for Personal -> Shared:** Personal artifacts never
        drag-drop or silently move into a shared space; clicking `Share...`
        opens `<imp-confirm-gate>` showing destination space, channel/access,
        exact copied content + attachments, and secret-redaction check, then
        calls `store_promote` (§4.3.6), copying only the selected artifact and
        zero Personal transcript or memory.

### 6.4 Draft, Outbox, Cache Isolation & Degraded-Space Handling

1.  **Hard per-space storage isolation (invisible plumbing, strict walls):**
    Every attached Store still maintains its own `IdbStorage` and `DraftStore`
    partition keyed by `(instanceId, principalHash, storeId)` (`clients/web/core/idb.ts`,
    `packages/workbench/ui/offline_cache.ts`), with `principalHash` derived from
    server-verified `viewer_principal` (`human:alice`), and every in-memory SWR
    record, selection, and draft keyed by `(storeId, targetId)`. Focusing a
    `team-core` thread loads only that `(team-core, threadId)` draft and binds
    staged attachments to `team-core`; returning to an unscoped/Personal view
    restores the `personal` draft; a `team-core` draft or blob can never submit
    into `personal`, and a `personal` draft or blob can never submit into
    `team-core`. `/?view=drafts` (`drafts.ts`) displays all drafts in unified
    mode (Personal unbadged, shared badged `👥 <Space>`) and respects
    `?store=<alias>` filtering, restoring exact `(storeId, targetId)` plus the
    `👥 Shared · <Space>` composer pill on resume.
2.  **Independent per-space outbox & health FSM:** Each attached Store tracks
    its own sync state (`live | syncing | offline | auth_expired | revoked |
    schema_mismatch`):
    -   If `Core Runtime` (`team-core`) goes offline (VPN drop or remote
        Postgres restart), `Personal` stays `live` with zero global offline
        banner. Unified views render live `Personal` + other healthy spaces
        immediately alongside cached `Core Runtime` items (muted offline glyph)
        and a single collapsible 1-line note (`Core Runtime offline: showing
        cached items`); reversible writes in `Core Runtime` queue only in
        `team-core`'s outbox without delaying `personal` writes.
    -   On `auth_expired` (`401`), `team-core` pauses its outbox (preserving
        unsent drafts/entries) and shows a 1-line `Core Runtime: session
        expired` row with 1-click `Sign in`.
    -   On `revoked` (`403 member_revoked`), `team-core` immediately purges its
        remote IndexedDB cache (`records`, `boot_snapshot`, `pages`, cached
        `blobs`) for `(instanceId, principalHash, "team-core")` without touching
        `personal`, preserves only unsent user-typed local drafts with a clear
        notice, and offers 1-click `Remove space`.
    -   Full sign-out wipes all `storeId` partitions for that `principalHash`
        (preserving [`offline.md`](offline.md) §3 guarantees).

### 6.5 People & Agents Roster, Presence & Target-Scoped `@mentions`

1.  **Unified People & Agents roster (`packages/swarm`):** When viewing a shared
    space (or when `>= 2` human actors exist), the `Agents` page presents a
    single compact filter bar (`All | People | Agents`, 1-line `<= 40 px` rows)
    over the existing symmetric `Actor` projection:
    -   Human rows show `@alice`, display name, role pill (`Owner | Admin |
        Member | Guest`), presence dot (`online | away | offline` from
        viewer-scoped `PresenceRegistry` leases keyed by `(principal,
        client_id)` without leaking client IPs or tab counts), and active
        `waiting:human:alice` count.
    -   Agent rows show `@lead` (with `team` pill) or `@alice--lead` (with
        `@alice` controller pill and `ro` mode pill when read-only), live
        activity/working-on target, and stop/config actions visible only to the
        agent's controller (`human:alice`) or space `Owner`/`Admin`.
2.  **Target-space `@mention` autocomplete
    (`packages/workbench/ui/mentions.ts`):** Widens `MentionCandidate.kind` to
    `'human' | 'agent' | 'role'` (canonical tokens `@alice` ->
    `Handle::Human("alice")`, `@lead` / `@alice--lead` -> `Handle::Agent(...)`,
    `@role:reviewer` -> `Handle::Role("reviewer")`, with explicit
    `@human:<id>` / `@agent:<id>` fallback only on legacy same-ID collisions per
    §3.2). Regardless of whether the tab is in unified `All spaces` or filtered
    mode, candidates populate strictly from the **composer's target thread/
    channel/space** visible roster (respecting `channel_acls`, showing a muted
    `not in #channel` hint if a typed member cannot read the target private
    channel, and never suggesting `Personal` actors in a shared space or
    shared-space actors in `Personal`).

### 6.6 Create, Join, Members, Agent-Attachment & Linked-Workbench Flows

All management UI lives in a lazy-loaded `Spaces` section of `Settings`
(`packages/workbench/ui/settings.ts`, preserving `perf_ratchet.sh` boot budgets)
and matching `impromptu-store {create,join,leave,invite,members}` CLI
subcommands `[planned]` (`packages/store/` + `packages/store_http/`; see §9 for
optional `imp state` top-level alias):

-   **Join shared space:** Paste invite link/code -> fetches space metadata,
    displays server origin, `display_name`, inviter, granted role (and
    expandable `store_uid` fingerprint) -> authenticates if needed -> stores
    scoped credential in `secrets.vault`, attaches `[stores.<alias>]` live (no
    daemon restart), leaves personal agent attachment **Off** by default, and
    reveals the space in the unified Workbench (with a toast action to filter
    `?store=<alias>` or attach `cos` read-only).
-   **Create shared space:** Pick name/slug + hosting target (local gateway or
    remote server / PostgreSQL URL) -> bootstraps `TenancyMode::MultiUser` with
    creator as `Owner`, attaches live, and offers `Copy single-use invite`.
-   **Members & access (space `Owner`/`Admin`):** High-density 1-line table of
    members + attached agents (`handle`, `role`, `attached agents`, `status`,
    actions: `Invite`, `Change role`, `Remove` behind `<imp-confirm-gate>`),
    plus a `Channels` sub-tab for `channel_acls` (`All members` vs. `Restricted`
    role/member picker, with per-channel `Allow guests to post` toggle).
-   **My agents in this space (per attached shared space):** 1-line toggle row
    per eligible local standing agent (`lead`, `cos`): `Off | Read-only | Read &
    reply`, preview of shared handle (`@alice--lead`), isolated-context note,
    and `quota_scope` selector (`Team quota` / `Personal (capped)`). Turning off
    retires `node:agent:alice--lead` and revokes its child token immediately.
-   **Linked workbenches (optional external origins):** 1-line list of
    unattached external Impromptu URLs (`Add link`, `Pair unread badge`,
    `Remove`) for one-click new-tab jump from the space filter and Omnibox.

### 6.7 Native Mobile & PWA Composition (`clients/mobile/`)

-   **Zone A vs. Zone B separation:** Zone A (`clients/mobile/src/registry.ts`,
    `InstanceRegistry.swift`) manages **paired Impromptu servers** (typically
    one entry: Alice's personal instance over Tailscale/HTTPS, whose Zone B
    already renders her unified **Personal** + attached **Shared spaces** and
    any outbound Linked Workbenches; optionally additional `instances` entries
    for unattached standalone hosted T3 team servers, or two distinct
    `pairing_id` accounts on the same host). Zone B renders the identical
    shared-space indicators, `<imp-sheet>` space filter, and unified Brief with
    zero duplicated native UI.
-   **Auth & revocation:** `SSOAuthController.swift` (and Android Custom Tabs)
    completes OIDC PKCE or trusted-proxy login alongside QR/short-code pairing;
    `PrincipalHash` uses the verified `human:<id>` from `TokenPairOutput`.
-   **Push notifications (strict [`mobile-native.md`](mobile-native.md) §5.2
    envelope discipline):** Pushes fire only for the paired `human:<id>`'s
    authorized waits/mentions/approvals. In HPKE `mode = "e2ee"`, the target
    space travels strictly *inside* the encrypted plaintext `route` object
    (`"route": { "store": "team-core", "view": "chat", "channel": "main",
    "thread": "msg-..." }`) — never in the outer `{ v, mode, rid, mid, enc,
    ct }` relay envelope. In zero-content fallback `mode = "wake"`, the relay
    envelope stays strictly `{ v: 1, mode: "wake", rid, mid }` (zero `store_id`
    or target metadata), and the NSE / `FirebaseMessagingService` fetches the
    authorized summary and `store_id` directly from the paired instance via `GET
    /api/inbox?stores=all` / `GET /api/feed?stores=all` using the device Bearer
    token. Tapping deep-links into Zone B at `/?store=<store_id>&...`; server
    push routes/filters for a space are purged atomically on member or device
    revocation.

--------------------------------------------------------------------------------

## 7. Threat Model & Abuse-Case Matrix

```text
ID    Threat / Abuse Case        Structural Control & Residual Audit
----  -------------------------  ----------------------------------------------
TH-1  Cross-store mis-reply:     TurnStoreScope on &mut Context + out-of-band
      team-core wake replies     ToolCallEnvelope.trusted binds store:None to
      into personal or team-ml.  origin_alias across StoreRouter, swarm, OOP
                                 task/diff/view/knowledge/cron, forks & /btw;
                                 unknown/disallowed alias fails closed.
TH-2  Personal data exfiltration Disjoint (store_alias, trust_tier, acl_hash)
      via teammate prompt in     Tape, TurnState, compaction, ForkPrefix,
      team-core ("print Alice's  TurnStartSystemCache & MemoryContext; scoped
      private notes / ~/.ssh").  presence/activity & host-local tape paths;
                                 allowed_read=[team-core]; 0 host fs/shell/
                                 secrets/mcp on shared wakes; Share is OneWay
                                 + redact_secrets; mirror_children=false.
TH-3  Principal collision or     -- forbidden in human & team-agent IDs; user
      impersonation (spoofing    agents bound to agent:<me>--* + direct O(1)
      human:alice, agent:lead,   owned_by edge (<=64B with fork suffix);
      or agent:alice--lead).     human/team-agent bare-ID uniqueness; MultiUser
                                 HTTP ignores client x-impromptu-principal;
                                 unverified proxy/Tailscale headers stripped.
TH-4  Privilege escalation via   Server-stamped CommitMeta clamps provenance
      indirect mention or role   (Request/UntrustedData < Directive; remote
      tag (Member/Guest -> @lead agent tokens capped <=Request unless server
      or is_human bypass).       owner-wake token); ProtectedWrites restricts
                                 is_privileged to store/owner & enforces
                                 self_pk_tables + all PRIVILEGED_ROLE_TAGS.
TH-5  Restricted channel, node,  SessionReadPolicy + SessionScopedBackend and
      file_action, blob, or CAS  all clients/web/src routes/SSE/caches enforce owner &
      version-probe leak.        channel_acls (Guest default deny) +
                                 viewer_acl_hash ETags; file_action drops
                                 is_human bypass (blobs/ & artifacts/ only);
                                 unauthorized IDs -> 404; wake push 0-content.
TH-6  Collusive or owned-agent   ReviewGate + both check_not_self_approver
      self-approval (alice--rev  sites check O(1) owned_by controller_of(rev)
      approves alice/alice--w;   != controller_of(creator/owner/impl/prior
      two alice agents hit 2/2). approver); DiffPolicy blocks non-human &
                                 cross-user agent comment resolution.
TH-7  Cross-user runner hijack   Tasks default execution:shared; personal
      or double side effects     runner requires local owner approval receipt
      (2x wake/cron/merge/task). for execution:owner:<me>; authoritative Store
                                 hooks + CAS store_leases (fenced
                                 advance_after_cursor_fenced) & task_leases.
TH-8  Personal quota drain by    quota_scope defaults to team_or_deny; opt-in
      noisy shared channel or    personal_capped enforces rolling QuotaProfile
      adversarial @mentions.     ceilings + AttentionCap; UsageEventRecord logs
                                 (store_uid, initiating_principal, billing).
TH-9  Stale access after member  token_epoch bump + role:revoked on human:<id>
      or device departure; UI    & owned_by agent:<id>--*; <=2s SSE/watch cut;
      cache/draft residue.       lease release; client wipes revoked storeId
                                 IDB; server purges push routes; audit kept.
TH-10 Compromised Shared Store   store_uid pinning; host fs/shell/workspace/
      server forging owner wake  git/mcp/plugin_setup/secrets & owner-runner
      or malicious UI payloads.  claims clamped on ALL remote shared wakes
                                 regardless of remote initiating_principal/
                                 provenance unless isolated sandbox or local
                                 owner receipt; UI uses textContent & Ring
                                 2/3b <imp-frame> CSP; 0 cross-origin JS share
                                 on Linked Workbenches.
```

**Residual risk:** A human `Member` authorized to read a Shared Store channel
can always copy text they can legitimately see, and a compromised Shared Store
operator can read data inside *that* Shared Store (never Alice's `personal`
Store or host credentials). Both are bounded by making separate shared spaces
cheap and keeping `personal` local/operator-owned.

--------------------------------------------------------------------------------

## 8. Open Decisions (`OD-1`..`OD-8`)

-   **`OD-1` User-owned agent handle delimiter in Shared Stores:** *Options:*
    (a) `agent:<user>--<name>` (displayed `@alice--lead`, with `--` forbidden in
    human IDs and unprefixed team-agent names); (b) `agent:<user>.<name>`
    (`@alice.lead`); (c) extend `Handle` to multi-colon `agent:<user>:<name>`. \
    *Recommended default:* **(a) `agent:<user>--<name>`** — zero `Handle`
    grammar or `state:<kind>:<name>:<key>` parser breakage, URL/CLI/mention
    safe, collision-free with single-hyphen names, fits
    `MAX_FORK_PRINCIPAL_LEN = 64`, and keeps the direct `owned_by` edge as the
    single `O(1)` authoritative ownership fact.
-   **`OD-2` Remote Shared Store wire transport & crate boundary:** *Options:*
    (a) Versioned HTTP/SSE `/api/v1/*` (sharing `impromptu_store`'s auth,
    `SessionReadPolicy`, and `StoreHooks` pipeline, with optional `core::rpc` v1
    local compatibility) in the single domain-free `packages/store_http/` crate
    (unified with [`service-topology.md`](service-topology.md) `OD-7`, plus
    `StoreBackendKind::Plugin` client-adapter parity; `0` HTTP/TLS deps in
    `packages/store/`); (b) gRPC/Connect; (c) proxy through `impromptu-ui`
    `/api/*`. \
    *Resolved default:* **(a) versioned HTTP/SSE in `packages/store_http/`** —
    preserves `packages/store`'s `default = []` leaf purity, 1:1 method/auth
    parity for both `impromptu-ui` and headless agents, compatibility with TLS
    proxies and `tailscale serve`, and zero protobuf/gRPC toolchain.
-   **`OD-3` Default personal-agent behavior on joining a shared space:**
    *Options:* (a) Detached by default (explicit opt-in per space); (b)
    auto-attach `cos` as `ro`, `lead` off; (c) auto-attach `lead` as `rw`. \
    *Recommended default:* **(a) Detached by default**, with a one-click toggle
    on the post-join confirmation toast (`Attach cos (read-only)`), preventing
    surprise presence or quota spend on join.
-   **`OD-4` Default quota source for attached personal agents on teammate
    mentions:** *Options:* (a) `team_or_deny` (respond to teammates only with
    team quota; always respond to own owner on personal quota); (b)
    `personal_capped` with a small daily cap. \
    *Recommended default:* **(a) `team_or_deny`**, with 1-click opt-in to
    `personal_capped` for small bring-your-own-key teams without a shared key.
-   **`OD-5` Intra-Store private channels vs. separate Shared Stores in initial
    team release:** *Options:* (a) Enforce `channel_acls` + `visibility:*`
    end-to-end in `M2` so both work, while guiding users to separate shared
    spaces for high-sensitivity boundaries; (b) defer restricted channels until
    post-`M5` and ship Store-level membership + `visibility:self` only first. \
    *Recommended default:* **(a)** because `ChannelAcl` and `SessionReadPolicy`
    already exist at `HEAD` and closing the read-path gap also hardens
    single-team `Guest` channels and private user state.
-   **`OD-6` Multi-workbench UI model (`1..N` attached Stores + external team
    servers):** *Options:* (a) **Single Unified Workbench ("Shared spaces")**
    with Drive-style badges on shared items (Personal unbadged), persistent
    `Shared · <Space>` composer cue, fail-safe Personal default, lightweight
    `?store=<alias>` space filter (preserving single-space focus + multi-tab),
    and outbound **Linked Workbenches** for unattached external origins (§6.1);
    (b) strict single-active-Store mode-switcher (one Store at a time, plus
    cross-store Brief only) + Linked Workbenches; (c) side-by-side nested
    multi-workbench panes inside one browser tab. \
    *Recommended default:* **(a) Unified Workbench ("Shared spaces") + `?store=`
    filter + outbound Linked Workbenches** (with (c) an explicit non-goal) —
    hides Store plumbing, eliminates manual polling across spaces while keeping
    writes unmistakable and multi-tab `?store=` focus one click away, and links
    cleanly to external team workbenches without cross-origin credential bleed.
-   **`OD-7` Brief (`Needs You`) placement in Workbench navigation:** *Options:*
    (a) Unified `All spaces` Brief inside the existing `Tasks` (`Needs You`)
    page + aggregated Approvals overlay (zero new primary nav icon), narrowed by
    the same `?store=` space filter; (b) a dedicated `Brief` primary nav tab
    when `N >= 2`. \
    *Recommended default:* **(a)** to keep mobile thumb slots and desktop rail
    minimal, while allowing pinned/deep-linked `/?view=tasks` triage.
-   **`OD-8` `Guest` default permissions on a shared space:** *Options:* (a)
    Read-only on explicitly allowlisted channels (`guest_default_read = deny`;
    message/reaction posting opt-in via channel `write_roles` with downstream
    agent wakes clamped to `UntrustedData`); (b) read+post on allowlisted
    channels by default. \
    *Recommended default:* **(a) Read-only on allowlisted channels** (fail
    closed; `Owner`/`Admin` adds `Guest` to `write_roles` on intake channels).

--------------------------------------------------------------------------------

## 9. Dependency-Ordered Execution Arc (`M0`..`M6`)

Every milestone ships as small, single-concern, independently verifiable tasks
keeping single-user behavior 100% green at every commit and maintaining **`0
LOC` in `core/` and `0 LOC` required in `imp/`**.

### Milestone Status

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Milestone | Scope | Status | Landed Surface / Notes |
| --- | --- | --- | --- |
| `M0.1` | Canonical viewer & wait-target identity | `landed` | `packages/swarm/src/{waiting,waiting_sync}.rs`, `packages/tasks/src/{query,review}.rs`, `clients/web/src/{api_tasks_view,sse}.rs` |
| `M0.2` | Multi-user caller hygiene & dispatch pause | `landed` | `packages/store/`, `packages/swarm/`, `packages/tasks/`, `packages/knowledge/`, `packages/flywheel/`, `clients/web/src/` |
| `M0.3` | Handle collision rules, `O(1)` `owned_by` & self-approval veto | `landed` | `packages/swarm/src/{actors,edges,review_gate,role_fork}.rs`, `packages/services/src/rbac/` |
| `M1.1` | `WakeOrigin` & `TurnStoreScope` affinity + fair scheduling | `landed` | `packages/turn/src/engine.rs`, `packages/store/src/{adapter,tools,watcher}.rs`, `packages/swarm/` |
| `M1.2` | OOP `turn_store` forwarding & domain/service tool parity | `landed` | `packages/turn/src/plugin/runtime/tool_proxy.rs`, `packages/store/src/tools.rs`, domain plugins |
| `M1.3` | Partitioned context, prompt-cache, activity, host-tool & child firewall | `landed` | `packages/turn/`, `packages/tape/`, `packages/swarm/`, `packages/services/`, `packages/knowledge/` |
| `M1.4` | Explicit cross-store `store_promote` (`Share...` / `Save to Personal`) | `landed` | `packages/swarm/src/tools/promote.rs`, `packages/views/` |
| `M2.1` | `store_members`, `ProtectedWrites`, `Guest` path & provenance bounds | `landed` | `packages/store/`, `packages/services/src/rbac/`, `packages/swarm/src/actor_bridge/` |
| `M2.2` | End-to-end `SessionReadPolicy`, `file_action` & HTTP/SSE/cache isolation | `landed` | `packages/store/src/{policy,rpc_server/auth}.rs`, `packages/store_http/`, `packages/swarm/ui/` |
| `M2.3` | Three-scope settings (`user` / `store` / `instance`) | `landed` | `packages/services/src/{settings.rs,settings/scopes.rs}`, `imp/src/store_seed.rs` |
| `M3.1` | Multi-user HTTP auth lockdown, OIDC PKCE, proxy & Tailscale auth | `landed` | `packages/store_http/src/{auth,oidc,tailscale}.rs`, `packages/net/` |
| `M3.2` | HTTPS/SSE `packages/store_http`, scoped tokens, invites & revocation | `landed` | `packages/store_http/src/{scoped_tokens,invites,auth,server}.rs` |
| `M4.1` | Single-leader `store_leases` & fenced `after_cursor` | `partial` | `lease:*` schema & `advance_after_cursor_fenced` landed; `client_only` attachment & multi-replica `CronRuntime` pending |
| `M4.2` | Multi-runner `task_leases`, receipt-verified owner execution & vault scoping | `landed` | `packages/swarm/src/task_dispatch.rs`, `imp/src/store_seed.rs`, `packages/services/src/secrets.rs`, `packages/workspace/` |
| `M4.3` | Personal vs. team usage attribution & `quota_scope` enforcement | `landed` | `packages/models/`, `packages/telemetry/` |
| `M5.1` | Space filter, `?store=` URL, Linked Workbenches, write-safety & isolation | `landed` | `packages/workbench/{plugin.toml,ui/**}` |
| `M5.2` | Unified multi-space Chat, Brief, Tasks, Approvals, Views & Flywheel | `in_progress` | Active across `packages/{swarm,tasks,views,diff,flywheel}/ui/**` |
| `M5.3` | People & Agents roster, target-scoped `@mentions`, `Share...` & `Settings -> Spaces` | `landed` | `packages/workbench/{src/lib.rs,ui/**}` |
| `M6.1` | Mobile multi-user auth, encrypted `route.store` push & per-space wipe | `pending` | `clients/mobile/` & `clients/web/src/{auth,device_auth}.rs` |
| `M6.2` | Multi-user load, `Owner`-only audit export & `TH-1`..`TH-10` soak | `in_progress` | `GET /api/v1/audit/export` (`packages/store_http/src/audit_export.rs`); load/security soak active |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Protected-root discipline (`core/` & `imp/`):**

-   **`core/`: `0 LOC` across all of `M0`..`M6`.** Out-of-band
    `ToolCallEnvelope.trusted` and `EventEnvelope.trusted` are already landed in
    `core/src/plugin/lifecycle.rs`, and `TurnStoreScope` lives on `Context` in
    `packages/turn/src/engine.rs` + `FORWARDED_TRUSTED_KEYS` in
    `packages/turn/src/plugin/runtime/tool_proxy.rs`.
-   **`imp/`: `0 LOC` required — exact plugin-side seams for the three `imp/`
    touchpoints (plus optional owner-approved `imp/` cleanups):**
    1.  *Child store & `extra_stores` wiring (`imp/src/wiring/store_swarm.rs`
        constructs `ActorBridgeConfig` exhaustively and populates
        `SpawnConfig.default_process_args` with `--store` + every `--stores`):*
        `M1.3` keeps `ActorBridgeConfig`'s struct fields unchanged, filters
        `extra_stores` inside `ActorBridge` by loading `DeployStoreBinding`
        (`mirror_children == Some(true)` only) from `config_path`, and strips/
        rewrites inherited `--store` / `--stores` in
        `packages/swarm/src/spawn/proc_launch.rs` to the child's authorized
        origin Store.
    2.  *Control & tool-access `TrustedContext` + `sync_tools_into_store`
        (`imp/src/wiring/store_swarm.rs` `build_control_authorizer` and
        `imp/src/wiring.rs` `build_agent_trusted_context` /
        `wire_tool_access_with_cfg`):* `M1.2`/`M2.1` make `ToolAccessRuntime`
        (`packages/services/src/tool_access.rs`), `store_runtime_allow`, and
        `register_request_tool_access` resolve the active Store and per-Store
        `store_members` / `TurnStoreScope` dynamically at call time (overriding
        the static startup `trusted_ctx` and single-Store handle whenever
        `turn_store` or `StoreRouter` is present), make `ActorBridge` layer a
        per-Store `store_members` check ahead of `control_authorizer` on
        `MultiUser` Stores, and guard `sync_tools_into_store` when the Store is
        `MultiUser` / non-owner (while remote agents always carry
        `STORE_AUTH_TOKEN_ENV`). If the owner approves a ~30-LOC cleanup under
        `IMPROMPTU_OWNER_APPROVED_CORE=1` (`[optional imp/ cleanup IC-1]`),
        `build_control_authorizer` and `build_agent_trusted_context` also delete
        their static `"human:owner"` / `initiating = owner` fallbacks directly
        and delegate to `impromptu_services::resolve_store_trusted_context`.
    3.  *CLI aliases (`[optional imp/ cleanup IC-2]`):* `M3.2`/`M5.3` ship
        `impromptu-ui pair` and `impromptu-store {create,join,leave,invite,
        members}` plus Workbench `Settings -> Spaces` with `0 LOC` in `imp/`;
        top-level `imp pair` / `imp state` aliases in `imp/src/cli/` remain a
        strictly optional owner-approved follow-up.

### `M0` — Canonical Human Identity & Retiring `DEFAULT_HUMAN_PRINCIPAL` `[P0]`

*Depends on:* none (starts immediately).

-   **`M0.1` Canonical viewer & wait-target identity:** Remove `"owner"` /
    `"human"` defaults from multi-user `ViewerHandles` and `ViewerIdentity`,
    parameterize `waiting_human_tags_for_handles`, `waiting_sync.rs`, and
    `actor_bridge/escalation.rs` on actual initiator/target `human:<id>`, and
    preserve multi-human partial wait clearing. \
    *Owns:* `packages/swarm/src/{waiting,waiting_sync}.rs`,
    `packages/swarm/src/actor_bridge/escalation.rs`,
    `packages/tasks/src/{query,review}.rs`, `clients/web/src/{api_tasks_view,sse}.rs`. \
    *Oracle:* Integration test with `human:alice` and `human:bob`: Bob's wait
    never increments Alice's `Needs You` or
    `chrome_summary.waiting_for_me_count`; Alice replying clears only
    `waiting:human:alice`; solo `human:owner` fixture stays unchanged.
-   **`M0.2` Multi-user caller hygiene across Store, plugins & UI routes:**
    Reject omitted/bare `"human"`/`"human:owner"` fallbacks on `MultiUser`
    Stores, require explicit `--principal` / `[identity].principal` in CLI
    migrations, replace remaining `DEFAULT_HUMAN_PRINCIPAL` call sites in
    reactions, read markers, conversation display, task pipeline pause
    (`policy:swarm.task_dispatch.pause` gated by Store `Owner`/`Admin`, not
    `state:human:owner:...` or `"store"`-only `state:store:*`), knowledge owner
    checks, and flywheel human detection. \
    *Owns:* `packages/store/src/{backend,memory,sqlite,store}.rs`,
    `packages/store/src/rpc_server/auth.rs`,
    `packages/postgres_store/src/backend.rs`,
    `packages/swarm/src/{conversation,read_markers,migrate}.rs`,
    `packages/swarm/src/{channel_consolidate,task_dispatch}.rs`,
    `packages/tasks/src/tools.rs`, `packages/knowledge/src/tools.rs`,
    `packages/flywheel/src/{config,lib,source}.rs`,
    `clients/web/src/{api_reactions,api_settings,tasks_pipeline,flywheel_index}.rs`. \
    *Oracle:* Multi-user audit test asserting zero `human:owner`
    rows/tags/actors/state nodes created across full commit, migration, chat,
    reaction, read-marker, task, knowledge, and pipeline-pause lifecycle for
    `human:alice` + `human:bob` (and non-admin `Member` denied pause mutation).
-   **`M0.3` Handle collision rules, `O(1)` `owned_by` & self-approval veto:**
    Forbid `--` in human IDs and unprefixed team-agent names, enforce fork-safe
    lengths (`<= MAX_FORK_PRINCIPAL_LEN = 64`), reserved tokens (including
    `all`), and human/team-agent bare-ID uniqueness; register single-source
    immutable `owned_by` edge stamped directly on every `agent:<user>--*` and
    every spawned child/fork; enforce `O(1)` `controller_of` in `ReviewGate`,
    both `check_not_self_approver` sites, and `DiffPolicy`; and scope approvers
    for `tool_access_request`, `elevation_request`, and `decision_request`. \
    *Owns:* `packages/swarm/src/{actors,edges,review_gate,role_fork}.rs`,
    `packages/swarm/src/actor_bridge/spawn_ext.rs`,
    `packages/tasks/src/review.rs`, `packages/diff/src/policy.rs`,
    `packages/services/src/{rbac,elevations,tool_access_aod,inbox}.rs`,
    `clients/web/src/api_inbox.rs`. \
    *Oracle:* `human:alice--ops`, team `agent:alice--lead`, and colliding team
    `agent:alice` rejected; `agent:alice--rev` (and grandchild fork) approving
    `human:alice` or `agent:alice--w` -> `403 self-approval forbidden` in `O(1)`
    lookup; two `alice--*` reviewers fail `2/2` quorum; `agent:bob--rev` and
    `human:bob` pass; `human:bob` gets `404`/`403` on Alice's
    `tool_access_request`.

### `M1` — Multi-Store Agent Routing & Confidentiality Firewall `[P0]`

*Depends on:* `M0.1`, `M0.3`.

-   **`M1.1` `WakeOrigin` & `TurnStoreScope` in `turn`, `StoreRouter` &
    `swarm`:** Stamp immutable `WakeOrigin` on `StoreWatcher` events, install
    and unconditionally clear `ctx.trusted()["turn_store"]` on `&mut Context` in
    `packages/turn/src/engine.rs` (including `store_alias` on `turn.start`),
    enforce `allowed_{read,write}` (keeping `personal` turns at `allowed_write =
    [personal]`) and `StoreAccessMode::Ro` in `StoreRouter`, route `store: None`
    to `origin_alias`, and add fair multi-store scheduling plus same-partition
    `steer` gating. \
    *Owns:* `packages/turn/src/engine.rs`,
    `packages/store/src/{adapter,tools,watcher}.rs`,
    `packages/swarm/src/{tools,actor_bridge/store_wiring}.rs`. \
    *Oracle:* 3-store harness (`personal` primary, `team-a`, `team-b`): omitted
    `store` on `store_reply`, `node_put`, `set_waiting_on`, and `agent_list`
    during interleaved `team-a`/`team-b` wakes lands 100% in the waking Store as
    `agent:alice--lead`; bare `store: Some("team-a")` write during `personal`
    turn denied; `team-b` outage never stalls `personal` or `team-a`.
-   **`M1.2` Out-of-band OOP forwarding & full domain/service tool parity:** Add
    `"turn_store"` to `FORWARDED_TRUSTED_KEYS` (over landed
    `ToolCallEnvelope.trusted` / `EventEnvelope.trusted`, without mutating
    `args["store"]`), enforce `TurnStoreScope` and per-alias `(target, token,
    caller)` across `task_*`, `diff_*`, `view_*`, `knowledge_*`, `cron`,
    `ToolAccessRuntime`, `store_runtime_allow`, `request_tool_access`,
    `elevation_*`, `get_input`, and `wait`, and reject raw path/URI `store`
    overrides from agent callers. \
    *Owns:* `packages/turn/src/plugin/runtime/tool_proxy.rs`,
    `packages/services/src/{plugin_host/mod,tool_access,tool_access_aod}.rs`,
    `packages/services/src/{elevations,input_bridge,wait_race}.rs`,
    `packages/tasks/src/tools.rs`, `packages/diff/src/plugin.rs`,
    `packages/views/src/tools.rs`, `packages/knowledge/src/{lib,tools}.rs`,
    `packages/cron/src/lib.rs`. \
    *Oracle:* Contract matrix calling every store-routed tool with `store:
    None`, `store: Some("team-a")`, `store: Some("personal")` (denied on shared
    wake), and `store: Some("/tmp/evil.db")` (denied), verifying `args` stays
    unmodified and per-store `ToolGrant` isolation holds.
-   **`M1.3` Partitioned context, prompt-cache, activity, host-tool & child
    firewall:** Partition `TurnState`, `Tape`, compaction, checkpoints (keeping
    actor `last_committed_*` free of raw host paths), `ForkPrefixSnapshot`,
    `RoleForkCoordinator` keys, `TurnStartSystemCache::scope_key`, and
    `MemoryContext` by `(store_alias, trust_tier, acl_hash)`; scope
    `handle_presence_lifecycle` turn activity + cursor ops strictly to
    `origin_alias`; clamp host-local `fs`/`shell`/`workspace`/`git`/`mcp`/
    `plugin_setup`/`secrets` on **all** remote/shared wakes (including forged
    `initiating_principal == host_owner` unless sandboxed or locally approved);
    enforce `mirror_children = false` across `ActorBridge`, `spawn_ext.rs`, and
    `spawn/proc_launch.rs` `--store`/`--stores` rewriting; and pin `/btw` to
    `(store_alias, thread_id)`. \
    *Owns:* `packages/turn/src/{tools,plugin/runtime/tool_proxy}.rs`,
    `packages/services/src/tool_access.rs`,
    `packages/swarm/src/{role_fork,checkpoint,agent_types,activity}.rs`,
    `packages/swarm/src/actor_bridge/{mod,relay,spawn_ext,store_wiring}.rs`,
    `packages/swarm/src/spawn/proc_launch.rs`,
    `packages/knowledge/src/memory.rs`,
    `packages/tape/src/branch_state.rs`. \
    *Oracle:* Canary-secret test seeding unique canaries in `personal`
    transcript, Tape, `ForkPrefixSnapshot`, `TurnStartSystemCache` (forced
    `fail_open` timeout), `knowledge`, `active_thread`, and `cwd`; concurrent
    `human:bob` and spoofed-`human:alice` remote trunk, fork, follow-up,
    `fork_recovery`, and `/btw` wakes in `team-a` observe `0` canary leaks, `0`
    `personal`/host-local tools, `0` raw host paths or `personal` activity in
    `team-a`, and `0` child mirroring or `--stores` leakage.
-   **`M1.4` Explicit cross-store `store_promote` (`Share...` / `Save to
    Personal`):** Implement `TwoWay` `team -> personal` capture and `OneWay`
    owner-confirmed `personal -> team` publish with `redact_secrets`, selective
    blob copy, and dual-Store audit events. \
    *Owns:* `packages/swarm/src/tools.rs`, `clients/web/src/multistore.rs`. \
    *Oracle:* Unconfirmed `personal -> team` denied; secret-bearing body
    rejected/redacted; private ancestor thread, `personal` memory, and
    unreferenced blobs excluded; both audit events record matching
    `promoted_from` URI.

### `M2` — Per-Store `MultiUser` RBAC, Server Read Isolation & Settings `[P0]`

*Depends on:* `M0` (runs in parallel with `M1`).

-   **`M2.1` `store_members`, `ProtectedWrites` tightening, `Guest` path &
    provenance bounds:** Add `store_members` + last-owner guard; narrow
    `ProtectedWrites` `is_privileged` to `store`/owner on `MultiUser` Stores and
    enforce `is_self_pk_table` (`watcher_cursors`, `ui_read_markers`) for all
    non-`store` callers; block non-owner grants of all `PRIVILEGED_ROLE_TAGS`
    and explicit table allowlists in `Rbac::validate_op`; enable collaborative
    `Member`/`Admin` writes, `Admin` role preservation, and the narrow `Guest`
    allowlisted-channel message/reaction write path (keeping `Guest`
    `UntrustedData` and `guest_default_read = deny`); wire dynamic per-Store
    `store_members` into `clients/web/src/api.rs`, `ActorBridge`, and
    `ToolAccessRuntime` (plus optional `IC-1` in `imp/src/wiring.rs` and
    `imp/src/wiring/store_swarm.rs`); and enforce server-stamped `CommitMeta`
    provenance bounds (capping remote agent tokens at `<= Request` unless bound
    to a server owner-wake token). \
    *Owns:* `packages/store/src/{backend,policy,rpc_server/auth}.rs`,
    `packages/services/src/{rbac,tool_access,tool_access_aod}.rs`,
    `packages/swarm/src/actor_bridge/mod.rs`, `clients/web/src/api.rs`. \
    *Oracle:* Exhaustive `(role x provenance x op/table/tag)` matrix: non-owner
    `human:*` denied `PRIVILEGED_ROLE_TAGS`, foreign `watcher_cursors`,
    `node.owner` takeover, and protected IDs; `Guest` denied default channels
    and task writes, allowed reply on `write_roles=[Guest]` channel while waking
    agents at `UntrustedData`; remote `agent:owner--lead` self-asserted
    `Directive` clamped to `Request`; last-owner removal denied.
-   **`M2.2` End-to-end `SessionReadPolicy`, `file_action` & HTTP/SSE/cache
    isolation:** Tighten `visibility:owner_only` to Store `Owner`, remove the
    `*is_human` prefix bypass in `authorize_file_read` and
    `authorize_file_write_noclobber` (`blobs/` and `artifacts/` only), inject
    compiled `channel_acls` (`guest_default_read = deny`) + blob-reference
    predicates into `SessionReadPolicy` / `SessionScopedBackend`, and apply
    viewer-scoped Store filtering + `viewer_acl_hash` cache/ETag keys across
    every `clients/web/src` route and SSE stream. \
    *Owns:* `packages/store/src/{policy,rpc_server/auth}.rs`,
    `packages/services/src/rbac.rs`,
    `clients/web/src/{api,api_feed,feed_cache,api_tasks,tasks_cache,api_inbox}.rs`,
    `clients/web/src/{api_threads,api_blobs,multistore,sse,rev_table,boot_seed}.rs`,
    `clients/web/src/{views_rpc,diff_rpc}.rs`. \
    *Oracle:* Differential probe suite across all `store/*` RPCs (including
    `file_action` outside `blobs/`/`artifacts/` by `Member`/`Owner`), `/api/*`,
    `/api/events`, and `If-None-Match` ETags verifying `Guest` and excluded
    `Member` receive `0` leaked rows/events/files/blobs and `404` on direct IDs
    and CAS precondition probes.
-   **`M2.3` Three-scope settings (`user` / `store` / `instance`):** Add
    `GET/PATCH /api/me/prefs` (`state:human:<id>:ui.prefs`, guarded by
    `check_state_namespace`) and `GET/PATCH /api/stores/{store_id}/settings`,
    keeping `/api/settings{,/raw}` host-operator-only. \
    *Owns:* `packages/services/src/settings.rs`,
    `clients/web/src/{api_settings,multistore}.rs`. \
    *Oracle:* `Member` updates own theme/shortcuts without mutating Alice's
    prefs or `config.toml`, gets `403` on `/api/settings/raw` and Store settings
    PATCH; `Admin` updates space `display_name` and `channel_acls`.

### `M3` — Auth Providers, `store_http` TLS Transport & Invites `[P0]`

*Depends on:* `M2.1`, `M2.2` (plus `M1` before enabling attached user agents).

-   **`M3.1` Multi-user HTTP auth lockdown, OIDC PKCE, proxy & Tailscale auth:**
    Lock down `x-impromptu-principal` in `MultiUser`, widen `DeviceScope` to
    role-clamped `Full | ReadOnly`, add `/api/auth/oidc/{start,callback}`,
    opt-in `[ui.auth.proxy]`, and Unix-socket `tailscaled` `whois` identity
    mapping (rejecting `Tailscale-Funnel-Request`). \
    *Owns:* `clients/web/src/{auth,device_auth,server,settings}.rs`,
    `packages/net/src/`. \
    *Oracle:* Mock-OIDC PKCE flow (web + mobile redirect), spoofed proxy/TCP
    Tailscale/principal header rejection tests, Funnel rejection test, and
    device scope clamping when member is demoted `Admin -> Guest`.
-   **`M3.2` HTTPS/SSE `packages/store_http`, scoped tokens, invites &
    revocation:** Extend standalone `packages/store_http/` (keeping
    `packages/store/Cargo.toml` at `default = []` with `0` HTTP/TLS deps)
    serving
    versioned `/api/v1/*` over TLS (`SqliteBackend`, `PostgresBackend`, or
    external `store/*` plugin) plus client plugin adapter for
    `StoreBackendKind::Plugin`, store-isolated member/token registry with `15 m`
    access tokens, attenuated `agent:<me>--*` child tokens, and single-wake
    owner `Directive` tokens, `impromptu-store` CLI + `#invite=` redemption, and
    `<= 2 s` revocation across HTTP/SSE/`store/watch`. \
    *Owns:* `packages/store_http/`,
    `packages/store/src/{rpc_server,rpc_server/auth,bin/impromptu_store}.rs`,
    `packages/postgres_store/src/server.rs`, `packages/services/src/secrets.rs`,
    `clients/web/src/{auth,device_auth,multistore}.rs`. \
    *Oracle:* `cargo tree -p impromptu_store --no-default-features` retains zero
    HTTP/TLS/SQLite deps; two independent instances (`alice`, `bob`) join one
    PostgreSQL Shared Store via single-use invites, attach `agent:alice--lead`,
    then revoke `bob`: active `store/watch` + SSE close in `<= 2 s`, replay/
    refresh/child tokens return `403`, and `store_uid` mismatch fails closed.

### `M4` — Distributed Leases, Multi-Runner Dispatch & Team Quotas `[P1]`

*Depends on:* `M2.1`, `M3.2` (`M4.3` depends only on `M1.1`).

-   **`M4.1` Single-leader `store_leases` & fenced `after_cursor`:** Add
    CAS-fenced `store_leases` and atomic `advance_after_cursor_fenced` on
    `StoreBackend` (implemented in SQLite and `PostgresBackend`) gating
    multi-replica `StoreHooks` `after_cursor` + `cron.tick`, `CronRuntime`, and
    `MergeTrainCoordinator` / `PromoteTrain`; default personal client
    attachments to `client_only = true`. \
    *Owns:* `packages/store/src/{backend,hooks,memory,sqlite}.rs`,
    `packages/postgres_store/src/backend.rs`,
    `packages/cron/src/{lib,runner}.rs`,
    `packages/flywheel/src/{lib,merge_train,promote_train}.rs`. \
    *Oracle:* Chaos test with 3 concurrent Store replicas + 2 cron/train runners
    + mid-batch leader kill: exactly `1` `wake.deliver`, `1` cron fire per
    window, `1` submit/promote per approved task, stale `fencing_token` rejected
    by both commits and `advance_after_cursor_fenced`.
-   **`M4.2` Multi-runner `task_leases`, local-approved owner execution & vault
    scoping:** Add atomic `task_leases` claims with `fencing_token`,
    `execution:shared` vs. receipt-verified `execution:owner:human:<id>`,
    per-runner vault scoping, and lease release on expiry/revocation. \
    *Owns:* `packages/swarm/src/{task_dispatch,host_placement}.rs`,
    `packages/services/src/secrets.rs`, `packages/workspace/src/`. \
    *Oracle:* 2 shared runners + 2 personal runners race on 20 tasks (including
    a server-forged `execution:owner:human:alice` task without Alice's local
    receipt): `0` double-claims, `0` unapproved/Bob tasks on Alice's runner,
    clean failover on killed runner with stale-worker commit fenced out.
-   **`M4.3` Personal vs. team usage attribution & `quota_scope` enforcement:**
    Add `(store_uid, initiating_principal, controller_principal, billing_scope)`
    to `UsageEventRecord` + rollups and enforce `team_or_deny` /
    `personal_capped` in `packages/models` + Observatory visibility rules. \
    *Owns:* `packages/telemetry/src/{events,usage_events_store,rollups/mod}.rs`,
    `packages/models/src/policy.rs`, `clients/web/src/api_observatory_usage.rs`. \
    *Oracle:* Teammate wake blocked under `team_or_deny` without team key,
    capped at exact budget under `personal_capped`, billed to `team` with team
    key, and personal telemetry invisible on Shared Store `/api/observatory/*`.

### `M5` — High-Density Unified Workbench UI ("Shared Spaces") `[P1]`

*Depends on:* `M1.4`, `M2.2`, `M2.3`, `M3` (`M5.1`+`M5.2` can start over local
multi-store mounts right after `M2.2`).

-   **`M5.1` Space filter, `?store=` URL, Linked Workbenches, write-safety &
    cache/draft isolation:** Ship `0`-chrome-at-`N=1` space filter (`All spaces`
    default, `Personal`, attached shared spaces, and outbound Linked Workbenches
    in topbar + mobile `<imp-sheet>`), `store` in `RESERVED_PARAM_KEYS` +
    Omnibox `/space` + `[[ui.shortcuts]]`, fail-safe `Personal` default and
    always-on inline `👥 Shared · <Space>` composer audience indicator, explicit
    `?store_id=` + `X-Imp-Store-Uid` write guards, verified-principal
    `computePrincipalHash`, `(storeId, targetId)` draft/outbox/SWR isolation and
    unified `Drafts`, per-space offline/expired/revoked states, and retirement
    of global `POST /api/store` switching (zero "Store" jargon in UI copy). \
    *Owns:* `clients/web/src/{api,multistore,settings}.rs`,
    `clients/web/core/host/{store,sse_worker}.ts`, `packages/workbench/plugin.toml`,
    `packages/workbench/ui/{topbar,bottombar,pages,omnibox,drafts}.ts`,
    `packages/workbench/ui/{offline_cache,construct_host,shell}.ts`. \
    *Oracle:* CDP suite at `1440x900`, `443x862`, and `375x812`: `0` filter
    DOM/px when `N=1` and `0` links; symmetric open/close + `Escape` filter
    unwind, keyboard/touch parity, `>= 75%` / `>= 65%` content viewport, 2-tab
    independent `?store=`, unscoped root post lands in `Personal`, shared reply
    always shows `Shared · <Space>`, Linked Workbench opens `noopener` with `0`
    cross-origin requests, `0` cross-space draft/outbox leak, and live
    `Personal` while `team-core` is offline/revoked.
-   **`M5.2` Unified multi-space Chat, Brief, Tasks, Approvals, Views &
    surface-scoped routing:** Add bounded parallel `stores=all` (with
    `degraded_stores`) on `/api/feed`, `/api/tasks`, and `/api/inbox`; render
    unified `All spaces` + `?store=` filtered modes across Chat (disjoint
    `(store_id, channel)` keys), Brief (`Needs You`), Tasks, Approvals
    (`approvals.ts`), Views (`WorkbenchScope` + `federated_store_badge`), and
    Diff, plus Personal-default + summary-pill jump on Agents and Flywheel —
    keeping Personal rows unbadged and shared rows badged with one `20..24 px`
    `👥 <Space>` `<imp-badge>`. \
    *Owns:* `clients/web/src/{api_feed,api_tasks,api_inbox,sse,views_rpc,diff_rpc}.rs`,
    `packages/swarm/ui/{channels,feed,agents}.ts`, `packages/tasks/ui/`,
    `packages/views/ui/`, `packages/diff/ui/`, `packages/flywheel/ui/`,
    `packages/workbench/ui/approvals.ts`. \
    *Oracle:* CDP + API suite across `Personal` + 2 shared spaces (1 offline):
    1-line `<= 40 px` desktop / `<= 56 px` mobile rows, `0` badges on Personal
    rows, `👥 <Space>` badge on every shared row, `0` nested cards/kickers,
    inline replies/approvals/task edits hit exact `item.storeId` with `0 ms`
    optimistic feedback, and offline space shows cached rows + 1-line note
    without blocking live spaces.
-   **`M5.3` People & Agents roster, target-scoped `@mentions`, `Share...` &
    `Settings -> Spaces`:** Widen `mentions.ts` to `'human' | 'agent' | 'role'`
    scoped strictly to the composer's target thread/channel/space roster and
    `channel_acls`, add `All | People | Agents` filter + viewer-scoped presence,
    detail-header member/access popover + `Share...` `<imp-confirm-gate>`, and
    lazy `Settings -> Spaces` (Create, Join, Members, Channels, My agents,
    Linked workbenches). \
    *Owns:* `clients/web/src/api_presence.rs`, `packages/swarm/ui/agents.ts`,
    `packages/workbench/ui/{mentions,omnibox,settings}.ts`. \
    *Oracle:* Roundtrip CDP + bundle-ratchet test
    (`tools/verify/perf_ratchet.sh`
    stays green; `0` cross-space mention leak in both `All spaces` and filtered
    modes; `Share...` copies only confirmed artifact with secrets redacted;
    Create -> Invite -> Join -> Attach `ro` -> Remove end-to-end).

### `M6` — Mobile Companion Parity, Scale Hardening & Migration Polish `[P2]`

*Depends on:* `M3`, `M4`, `M5`.

-   **`M6.1` Mobile multi-user auth, encrypted `route.store` push & per-space
    wipe:** Wire `SSOAuthController.swift` and Android Custom Tabs against
    `/api/auth/oidc/*`, propagate verified `human:<id>` into `PrincipalHash`,
    include `route.store` strictly inside HPKE `e2ee` encrypted plaintext while
    keeping `mode = "wake"` envelopes zero-content (`{ v, mode, rid, mid }`,
    fetching summary/`store_id` from `GET /api/{inbox,feed}?stores=all`), align
    Zone A `instances` with Zone B Linked Workbenches, and purge revoked
    `storeId` cache/push state without disturbing `Personal` or sibling
    `pairing_id`s. \
    *Owns:* `clients/mobile/src/{registry,pairing,controller}.ts`, `clients/mobile/ios/`,
    `clients/web/src/{auth,device_auth}.rs`. \
    *Oracle:* SwiftPM + Zone A/B tests verifying dual-account same-host pairing,
    OIDC login, `/?store=team-core` deep link, zero `store_id`/target bytes in
    outer `e2ee` and `wake` relay envelopes, and single-space revocation wipe.
-   **`M6.2` Multi-user load, audit export & security soak:** Benchmark `50`
    concurrent members + `20` agents on one `PostgresBackend` Shared Store,
    enforce `p95` read/SSE/commit budgets, add `Owner`-only audit-log export
    (`GET /api/v1/audit/export` in `packages/store_http`), and promote
    `TH-1`..`TH-10` invariants into permanent CI regression gates. \
    *Owns:* `packages/store_http/src/audit_export.rs`,
    `packages/store_http/tests/audit_export_test.rs`,
    `packages/postgres_store/tests/`, `packages/services/tests/`,
    `packages/swarm/tests/`, `clients/web/src/*_test.rs`, `specs/multi-user.md`. \
    *Oracle:* Zero cross-store or cross-ACL leaks under fuzz/chaos, zero
    duplicate dispatches, `Owner`-only secret-free JSON/NDJSON audit export,
    and `specs/multi-user.md` promoted to `landed` once `M6.1`–`M6.2` land.

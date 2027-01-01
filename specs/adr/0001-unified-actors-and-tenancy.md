---
title: "ADR 0001: Unified Store Tenancy and Symmetric Actors"
status: active
summary: Collapse single/multi-user Store tenancy (N=1 == N>1) and unify humans and agents as Actors while keeping agent/ a package.
updated: 2027-01-01
---

# ADR 0001: Unified Store Tenancy and Symmetric Actors

-   **Status:** Accepted (Phase 0 specification; implementation pending in
    Phases 1--4)
-   **Date:** 2027-01-01
-   **Amends:** Dual-mode tenancy and split `human:`/`agent:` identity sections
    of `specs/multi-user.md`, `specs/scoped-state.md`, and `ARCHITECTURE.md`
    (synced in Phase 4)
-   **Scope:** Specification only (`0` runtime code edits). `specs/adr/` is
    created lazily per `skills/specify/SKILL.md:81-83`; no nested uppercase
    `README.md` index is added because `tools/verify/doctor.sh:10304`
    restricts nested ADR filenames to `^specs/adr/[a-z0-9][a-z0-9_-]*\.md$`.
-   **Conventions:** `MUST`, `MUST NOT`, `SHOULD`, and `MAY` follow RFC 2119.
    Every `file:line` citation and count is verified against repository `HEAD`
    as of 2027-01-01.

Impromptu collapses separate single-user and multi-user Store modes into one
uniform `{ owners, members }` tenancy model where single-user is simply `N = 1`,
and unifies humans and agents under one `Actor` identity (`Sovereign` vs
`Delegated { sponsor, ceiling }`) with `0..N` decoupled `Credential`
attachments. Local `127.0.0.1` zero-friction access moves strictly to the HTTP
edge, multi-user UI chrome derives strictly from `sovereign_actors.len() > 1`,
and `agent/` remains an independent package outside `core/` and `state/store/`.

--------------------------------------------------------------------------------

## 1. Context & Problem Statement

Impromptu began local-only with an implicit `human:owner` caller on
`127.0.0.1`. When shared Stores and remote authentication landed, a boolean
`multi_user` flag and dual-mode enums were layered onto the existing substrate
instead of treating a one-person Store as an `N = 1` instance of the same
roster. Separately, human accounts and agent identities grew across disjoint
tables, graph-node prefixes, revocation tags, and token files.

Auditing live `HEAD` reveals concrete drift and duplicated policy caused by
this split:

1.  **Six dual-mode enums and three wrapper structs:**
    `PolicyTenancyMode` is duplicated in `core/src/state/policy.rs:210` and
    `state/store/src/policy/model.rs:211`, alongside `TenancyMode`
    (`packages/services/src/rbac.rs:67`), `PrincipalAccess::SingleUser`
    (`state/store/src/rpc_server/read_policy.rs:172`), `ProvenanceMode`
    (`packages/knowledge/src/memory.rs:115`), and `BridgeTenancy`
    (`packages/swarm/src/actor_bridge/mod.rs:167`), plus
    `ApprovalStoreTenancy` (`packages/computer/src/host/approval.rs:91`),
    `GrantorTenancy` (`packages/flywheel/src/merge_train/shell.rs:1288`), and
    `StoreTenancyProbe` (`packages/services/src/settings/scopes.rs:1228`).
2.  **Five synonymous `store:meta` encodings (with case drift):**
    `is_multi_user_meta_body` (`core/src/state/seam.rs:1300-1305`) checks
    `profile == "shared"`, `tenancy == "multi_user"`,
    `/tenancy/mode == "multi_user"`, and `multi_user == true` (case-sensitive).
    `is_multi_user_store_meta` (`state/http/src/auth.rs:2046-2056`) adds
    case-insensitive `profile == "shared"` and a fifth encoding, tag
    `mode:multi-user`. `store_meta_forces_shared`
    (`core/src/state/seam.rs:1445-1464`) applies a stricter inverted check.
3.  **Divergent tenancy probes:** Over 20 `is_*multi_user*`,
    `probe_*multi_user*`, and `config_*multi_user*` helpers plus five
    `store_members_*populated*` helpers disagree on semantics:
    -   `packages/swarm/src/waiting.rs:1581-1632` ignores both `store:meta` and
        `store_members`, checks `policy:rbac` first, swallows read errors via
        `.ok()`, and falls back to `human_actor_nodes_indicate_multi_user`
        (returning `false` whenever any live `human:owner` node exists).
    -   `state/store/src/policy.rs:1889-1895` returns `Ok(false)` when
        `state` is `None`, whereas the duplicate
        `packages/swarm/src/commit_policy.rs:124-139` returns
        `Err(CommitError::Backend(...))`.
    -   `imp/src/store_server.rs:1658` calls
        `store.is_multi_user().unwrap_or(false)`, and
        `imp/src/wiring.rs:301-310`
        (plus `imp/src/wiring/store_swarm.rs:990-999`) falls back to
        `TenancyMode::single_user("human:owner")` (and to `"human:owner"` even
        for an empty `MultiUser` owner set).
4.  **Asymmetric enforcement across modes:**
    -   When `!multi_user`, `state/store/src/policy/engine.rs:1106` and
        `state/store/src/policy/engine.rs:1357` treat any `human:*` caller as
        `Owner` (even a distinct `human:*` when `owner == "human:owner"`).
    -   `evaluate_store_member_access` (`state/http/src/auth.rs:2147-2156`)
        returns `Ok(false)` early outside multi-user mode, skipping both
        `principal_node_revoked_reason` and `device_scope` clamping.
    -   `CommitValidator` (`core/src/state/seam.rs:1254-1261`) runs a
        two-pass retry for human callers (`multi_user = true, privilege = None`
        first, then retry on denial) while defaulting non-human callers to
        `ctx.auth.multi_user = false`.
    -   `human:owner` is simultaneously the implicit fallback for omitted
        callers (`core/src/state/backend.rs:671-678`) and hard-rejected once a
        Store becomes shared (`core/src/state/backend.rs:630-634`,
        `core/src/state/seam.rs:1382`,
        `packages/services/src/rbac/members.rs:513`), creating a migration
        cliff when inviting a second person.
5.  **Split human-vs-agent identity and duplicated cruft:**
    -   Humans live in `store_members`
        (`packages/services/src/rbac/members.rs:121-142`, with 1:1
        `external_iss`/`external_sub` baked into the row) plus `human:<id>`
        nodes; agents live only in `agent:<id>` nodes
        (`packages/swarm/src/actors.rs:398`) with ownership inferred from
        `owned_by` edges (`core/src/state/approval.rs:346`), the
        `agent:<owner>--<name>` string delimiter
        (`core/src/state/seam.rs:1291`), or prefix heuristics such as
        `starts_with("worker")` / `starts_with("plugin:")`
        (`packages/services/src/rbac.rs:133`).
    -   `principal_node_revoked_reason` (`state/http/src/auth.rs:2062-2087`)
        rejects deleted `agent:*` tombstones while treating deleted `human:*`
        tombstones as absent.
    -   Twenty production revocation-tag constants exist across 14 crates
        (Section 6.5): 3 check 7 tags, 16 check 4 tags, and 1 stamps 2 tags.
        Even inside `packages/computer/`,
        `packages/computer/src/command_handlers.rs:92` checks 7 tags while
        `packages/computer/src/host/approval.rs:87` checks 4.
    -   `enforce_owner_only_in_multi_user` (`core/src/state/policy.rs:289`,
        `state/store/src/policy/model.rs:258`, `imp/src/store_seed.rs:456`) is
        write-only and never read anywhere in policy evaluation.
    -   `clients/web/src/device_auth.rs` (2,194 lines) duplicates
        `state/http/src/device_auth.rs` (3,844 lines) for
        `<auth_dir>/devices.db`, even though `imp/src/cli/pair.rs:17` already
        imports `impromptu_store_http::DeviceAuthStore`.
    -   `AuthenticatedIdentity` (`state/http/src/auth.rs:281-316`) carries six
        overlapping boolean provenance flags instead of one typed credential
        kind.
    -   Eleven separate identity and credential stores exist (Section 6.4).

--------------------------------------------------------------------------------

## 2. Decision Summary

1.  **One Store tenancy model (`N = 1 == N > 1`):** Delete every
    `SingleUser`/`MultiUser` enum, `store:meta` tenancy field/tag,
    `IMP_MULTI_USER`, and `--multi-user`. Every Store holds one uniform
    `StoreRoster { owners, members }` backed by the `actors` table. Inviting a
    second human inserts a row; zero mode switch occurs.
2.  **One symmetric `Actor` identity, one authority asymmetry:** Every human
    and every agent is an `actor:<id>` sharing handle, profile, presence/lease,
    scopes/channels, messages, tasks, `Protocol::bind()`, wakes, and
    `(What, Where, When)` permissions. Authority is read strictly from
    `ActorRecord.kind` (never from an ID prefix):
    `ActorKind::Sovereign { role: Owner | Member }` (trust root) vs
    `ActorKind::Delegated { sponsor, root_sponsor, depth, ceiling }` (strictly
    attenuated `<= sponsor`, never self-approving).
3.  **Decoupled `0..N` `Credential` attachments:** Every auth transport
    resolves uniformly to `(actor_id, credential_id, scopes)` via
    `ResolvedAuth`. Non-secret metadata and external identity bindings live in
    `actor_credentials`; secret verifiers and SHA-256 digests stay strictly in
    the `0700` `auth_dir` (`0600` files, outside every Store parent directory,
    never in `store/export`).
4.  **`agent/` stays a package:** Zero LLM, model, prompt, `Turn`, session,
    `InboxBroker`, `AgentTypeId`, or agent-loop logic enters `core/` or
    `state/store/`. `agent/` authenticates and operates strictly via the
    uniform `Actor`, `Credential`, and `Protocol` contracts.

--------------------------------------------------------------------------------

## 3. Considered Options

### 3.1 Store Tenancy Model

-   **Option A -- Keep `SingleUser` / `MultiUser` and tighten probes:**
    Rejected. Preserves two RBAC code paths, the `human:owner` rejection cliff,
    and recurring drift between `N = 1` and `N > 1` behavior.
-   **Option B -- Uniform `StoreRoster { owners, members }` (chosen):**
    `N = 0` (unclaimed), `N = 1` (solo), and `N > 1` (shared) execute the exact
    same authorization engine. Loopback convenience lives solely at the HTTP
    edge; UI disclosure derives from `sovereign_actors.len() > 1`.

### 3.2 Principal ID Grammar

-   **Option A -- Keep `human:<id>` and `agent:<id>` prefixes permanently:**
    Rejected. Keeps `agent` baked into the Store ID grammar and invites
    callers to infer authority from string prefixes (`is_human_principal`,
    `is_agent_principal`).
-   **Option B -- Canonical `actor:<id>` with `legacy_principal` index
    (chosen):** Authority lives solely in `actors.kind`. Existing stores
    migrate structured columns once in `migrate_v5_unified_actors` and retain
    an immutable, unique `legacy_principal` column strictly for lossless
    display/lookup of historical free-form JSON payloads and one-shot
    `auth_dir` migration (never as a write-time fallback or privilege signal).
    Reserved internal `store` (`STORE_PRINCIPAL`, `core/src/state/wire.rs:23`)
    stays unchanged and is never an external `Actor`.

### 3.3 `SovereignRole` vs Existing Four-Role `store_members`

Today `StoreMemberRole` (`packages/services/src/rbac/members.rs:40-45`) has
`Guest | Member | Admin | Owner`, and `PrincipalRole`
(`packages/services/src/rbac.rs:143-149`) / `PolicyRole`
(`core/src/state/policy.rs:61-67`) add `Agent`.

-   **Option A -- Keep `Owner | Admin | Member | Guest` on `Sovereign`:**
    Rejected as the primary model because it duplicates access tiers that
    belong in ceilings and `(What, Where, When)` grants. (Retained only as a
    note: `Agent` is removed from roles in both options because delegation is
    `ActorKind::Delegated`.)
-   **Option B -- `SovereignRole::{Owner, Member}` plus explicit `admin`
    capability and `ActorCeiling` (chosen):** Keeps the two-tier trust root
    (`Owner` issues `Directive` and governs the Store; `Member` issues
    `Request` by default) while mapping existing `admin` and `guest` rows
    losslessly with **zero** privilege widening (Table in Section 4.2). A
    migrated `guest` receives `max_auth_scope = ReadOnly`,
    `max_provenance = UntrustedData`, `can_delegate = false`, and
    `can_approve_decisions = false`; a migrated `admin` receives an explicit
    `store.admin` capability grant (`CommitPrivilege::Admin`, still `Request`
    provenance, never able to promote/demote an `Owner`).

### 3.4 `Actor` Storage Layout

-   **Option A -- Graph `Node` only (`actor:<id>`):** Rejected. Forces every
    auth/commit check to parse up to 16 KiB of profile/package `spec`/`meta`
    JSON, lacks `table_rev` ETag invalidation, and mixes self-editable profile
    fields with protected authority fields.
-   **Option B -- Authoritative `actors` ORM table + `actor:<id>` graph `Node`
    (chosen):** `actors` (replacing `store_members`) is the sole source of
    truth for `kind`, `role`, `sponsor_id`, `root_sponsor_id`, `ceiling`,
    `status`, and `epoch`, with `O(1)` `TableGet`, `TableVersion` CAS for the
    atomic last-`Owner` guard, and `table_rev:actors` for weak ETags and SSE
    invalidation. The paired `actor:<id>` `Node` holds profile, presence,
    edges, and opaque package-owned `spec`/`meta`, and is **never** consulted
    for authority or revocation.

### 3.5 `Credential` Storage Layout

-   **Option A -- Store all credential records and digests inside `Store`:**
    Rejected. Breaks the existing invariant in
    `state/http/src/device_auth.rs:4-8` and `state/http/src/invites.rs:148`
    that token digests and pairing state stay outside mounted Store trees and
    never leak through `store/export`.
-   **Option B -- Split non-secret metadata (`Store`) and verifiers
    (`auth_dir`) (chosen):** Protected `actor_credentials` in `Store` holds
    only non-secret metadata and immutable external identity bindings
    (replacing `store_members.external_iss`/`external_sub` and
    `store:tailscale_owner_pin`). All digests, refresh hashes, session
    cookies, HMAC keys, invite hashes, and high-frequency `last_used_at_ms`
    timestamps stay in `0700` `<auth_dir>/` (`0600` files).

--------------------------------------------------------------------------------

## 4. Canonical Design

### 4.1 Unified Store Tenancy (`N = 0`, `N = 1`, `N > 1`)

Every Store exposes one roster projection derived from active `Sovereign` rows
in `actors` (and shared by `PolicyRbacDoc.roster` and `RbacConfig.roster`,
replacing all six dual-mode enums):

```rust
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemberEntry {
    #[serde(default)]
    pub is_admin: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ceiling: Option<ActorCeiling>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreRoster {
    /// Invariant: `owners ∩ members.keys() == ∅` (rejected on overlap).
    pub owners: BTreeSet<ActorId>,
    #[serde(default)]
    pub members: BTreeMap<ActorId, MemberEntry>,
}
```

-   **No implicit caller fallback:** Empty caller, `OMITTED_ACTOR`
    (`core/src/state/wire.rs:58`), and bare `"human"` `MUST` fail closed on
    every commit for all `N`. `actor:owner` is an ordinary, credential-bound
    `ActorId` when present in `actors` -- neither implicitly granted when
    omitted nor banned when `N > 1`.
-   **`store_meta` table vs `store:meta` node:** Keep the SQLite key-value
    table `store_meta` (`store_uid`, `events_floor_seq`, `schema_version`,
    `table_rev:*`, `__table_spec__:*`; `state/store/src/sqlite.rs:1447-1449`,
    `core/src/state/wire.rs:42, 57`). Remove all tenancy keys (`profile`,
    `tenancy`, `multi_user`) and tag `mode:multi-user` from the `store:meta`
    graph node (`STORE_META_NODE_ID`, `core/src/state/seam.rs:59`).
-   **HTTP edge auth matrix (not Store mode):** Let `S` be the count of
    non-revoked (`Active | Disabled`) `Sovereign` rows in `actors` (counting
    `Disabled` prevents temporarily disabling a second user from silently
    reopening loopback auto-binding).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| State | Direct, unforwarded, same-origin `127.0.0.1`/`::1` | Non-loopback peer, forwarded request, or non-loopback `imp state --http` |
|---|---|---|
| `S = 0` (unclaimed) | Local `imp up` (no `--allow-remote`, no external auth) bootstraps 1 `Sovereign { Owner }`. | Fails closed (`401`/`403`) except single-winner atomic CAS first-owner claim (`--cloud-bootstrap`, Tailscale `owner_login`, or `imp state seed --owner`). |
| `S = 1` (solo) | `imp up` injects `LoopbackSession` `auto_bearer` bound to that exact `Active` `Sovereign` `Owner` (never a `Disabled` row or a `Member`) iff all existing guards in `imp/src/store_server.rs:2673-2678` hold (`!allow_remote`, `!env_has_ui_token`, `!config_token_blocks_loopback`, `!remote_or_proxy_without_device_auth`, `!any_external_auth`). | Strictly requires a valid `Credential` (fails closed `401`/`403`). Note `imp/src/default_config.rs:120` binds LAN only when `device_auth` gates non-loopback peers. |
| `S > 1` (shared) | `auto_bearer` is disabled automatically (zero new config keys) so another local OS/SSH user cannot impersonate the first owner. Existing `HttpOnly` `imp_ui_device` cookies stay valid. | Strictly requires a valid `Credential` (fails closed `401`/`403`). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

-   **Seamless `S = 1 -> S = 2` continuity:** When the local owner opens the
    UI over `LoopbackSession` and creates an invite (`POST /api/v1/invites`),
    the HTTP edge `SHOULD` mint an `HttpOnly` `PairedDevice` browser session
    cookie (`imp_ui_device`) for that owner (if absent) so their active
    browser stays signed in without interruption when the invitee redeems and
    `S` flips to `2`.
-   **Decoupling `StoreProfile` from tenancy:** Today
    `try_resolve_store_profile_backend` (`core/src/state/seam.rs:1469-1498`)
    returns `StoreProfile::Shared` whenever `store_members_is_populated` is
    `true`. Populating `actors` on an `N = 1` Store without changing this
    would flip `resolve_client_only` (`core/src/state/seam.rs:625-638`) to
    `true` and silently disable local cron/automations
    (`packages/automations/src/lib.rs:1254`). `StoreProfile` `MUST` become a
    pure attachment-trust projection: `Personal` iff `primary`,
    `configured != Some(Shared)`, local/loopback (or explicitly `Personal`),
    and `S <= 1`; `Shared` otherwise (with explicit `client_only` override
    preserved).
-   **UI progressive disclosure:** Multi-user chrome (member badges, assignee
    pickers, per-user filters, audience toggle) `MUST` derive strictly from
    `sovereign_actors.len() > 1` (active `Sovereign` actors visible to the
    viewer), never from a `multi_user` flag. Static `user_name` on
    `/api/mvp/plugins` (`clients/web/src/static_host.rs:202`,
    `imp/src/ui_bridge.rs:432-439`) is replaced by the authenticated actor's
    profile returned by `GET /api/auth/status`.

### 4.2 Unified `Actor` Model

Canonical identifier: `ActorId` formatted `actor:<id>` where `<id>` is
lowercase ASCII matching `validate_id` with no `:` or control/whitespace
characters (max 112 bytes so `actor:<id>` and `state:actor:<id>:<key>` fit
within existing tag and 256-byte node-ID limits). `Handle`
(`core/src/state/wire.rs:628-633`) becomes `Actor(ActorId) | Role(String) |
Node(String)`.

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SovereignRole {
    Owner,
    Member,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorStatus {
    Active,
    /// Reversible suspension (by Owner, admin-granted Member for non-Owners,
    /// or its Sovereign `root_sponsor` for a Delegated actor; a Delegated
    /// parent may disable/revoke a descendant but never re-enable it).
    Disabled,
    /// Terminal, irreversible revocation.
    Revoked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActorCeiling {
    /// Promoted from `state/http/src/auth.rs:206` into `core::state` (and
    /// re-exported by `state/http/`). For Delegated, strictly `<= Peer`.
    pub max_auth_scope: AuthScope,
    /// For Delegated actors, strictly `<= CommitProvenance::Request`.
    pub max_provenance: CommitProvenance,
    /// Allowed Scoped State `scope_id`s. Empty set means zero scopes
    /// (fail-closed); `None` means unrestricted for Sovereign actors
    /// (subject to Scope/channel ACLs); rejected for Delegated actors
    /// (explicit subset required, e.g. `{"default"}` on `imp up`).
    pub read_scopes: Option<BTreeSet<String>>,
    /// Must satisfy `write_scopes <= read_scopes`.
    pub write_scopes: Option<BTreeSet<String>>,
    /// Optional further intersection with `channel_acls` (`None` = inherit).
    pub channels: Option<BTreeSet<String>>,
    /// Whether this actor may create child `Delegated` actors.
    pub can_delegate: bool,
    /// Always `false` for `Delegated`; `false` for guest-clamped `Member`s.
    pub can_approve_decisions: bool,
    /// Upper bound on `core::tool::DoorClass` (Read <= TwoWay <= OneWay).
    pub max_door_class: DoorClass,
    /// Optional hard expiry (`now_ms < expires_at_ms`).
    pub expires_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ActorKind {
    Sovereign {
        role: SovereignRole,
        /// Explicit non-owner Store-admin grant (always `false` for `Owner`,
        /// which already holds full authority; never grants `Directive`).
        #[serde(default)]
        is_admin: bool,
        /// Optional narrowing ceiling (used for guest-clamped `Member`s).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ceiling: Option<ActorCeiling>,
    },
    Delegated {
        /// Immediate parent (`Sovereign` or `Delegated`).
        sponsor: ActorId,
        /// Materialized `Sovereign` trust root for `O(1)` routing/quorum.
        root_sponsor: ActorId,
        /// `1` under a `Sovereign`, `parent.depth + 1` otherwise; `<= 8`.
        depth: u8,
        /// Mandatory monotonic ceiling (`<= sponsor`).
        ceiling: ActorCeiling,
    },
}
```

**Lossless mapping from existing `store_members` roles and statuses:**

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Legacy value | Unified `ActorKind` / `ActorStatus` | `CommitPrivilege` | `CommitProvenance` | `AuthScope` cap |
|---|---|---|---|---|
| `role = "owner"` | `Sovereign { role: Owner, is_admin: false, ceiling: None }` | `Owner` | `Directive` | `Owner` |
| `role = "admin"` | `Sovereign { role: Member, is_admin: true, ceiling: None }` | `Admin` | `Request` | `Peer` |
| `role = "member"` | `Sovereign { role: Member, is_admin: false, ceiling: None }` | `None` | `Request` | `Peer` |
| `role = "guest"` | `Sovereign { role: Member, is_admin: false, ceiling: Some(GUEST_CEILING) }` (`ReadOnly`, `UntrustedData`, `can_delegate: false`, `can_approve_decisions: false`, `max_door_class: Read`) | `None` | `UntrustedData` | `ReadOnly` |
| `agent:<id>` node | `Delegated { sponsor, root_sponsor, depth, ceiling }` | `None` | `<= Request` | `<= Peer` |
| `status = "active"` | `ActorStatus::Active` | unchanged | unchanged | unchanged |
| `status = "suspended"` or tags `disabled`, `status:disabled`, `status:suspended` | `ActorStatus::Disabled` | `None` | `UntrustedData` | denied (`403`) |
| `status = "revoked"` or tags `revoked`, `status:revoked`, `role:revoked`, `rbac:denied`, or deleted tombstone | `ActorStatus::Revoked` | `None` | `UntrustedData` | denied (`403`) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Note: `is_admin` on `Sovereign { role: Member }` is a compact transitional
bridge to existing `CommitPrivilege::Admin` rules (such as
`policy:store.settings`, `policy:swarm.task_dispatch.pause`, and
non-privileged member management); in Phase 4 it maps directly onto a
`store.admin` `(What, Where, When)` rule in `packages/permissions/` or stays
as the single Store-level admin bit enforced by `state/store/` without
coupling `state/store/` to `packages/permissions/`.

**Authoritative `actors` ORM table (versioned, protected, silent writes
forbidden, replaces `store_members`):**

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Column | Type | Notes |
|---|---|---|
| `actor_id` (PK) | `Text` | Canonical `actor:<id>`; immutable. |
| `handle` | `Text` | Unique lowercase display handle (mutable without rewriting history). |
| `kind` | `Text` | `"sovereign"` or `"delegated"`; immutable after creation. |
| `role` | `Option<Text>` | `"owner"` or `"member"` for `sovereign`; `NULL` for `delegated`. |
| `is_admin` | `Int` | `0` or `1`; `1` permitted only when `kind = "sovereign"` and `role = "member"`. |
| `sponsor_id` | `Option<Text>` | `NULL` for `sovereign`; required `actor:<id>` for `delegated`. |
| `root_sponsor_id` | `Option<Text>` | `NULL` for `sovereign`; required `sovereign` `actor:<id>` for `delegated`. |
| `depth` | `Int` | `0` for `sovereign`; `1..=8` for `delegated`. |
| `ceiling_json` | `Option<Text>` | Canonical `ActorCeiling` JSON (`<= 8 KiB`); required for `delegated`. |
| `status` | `Text` | `"active"`, `"disabled"`, or `"revoked"`. |
| `epoch` | `Int` | Monotonic `>= 1`; incremented on status, role, sponsor, or ceiling change. |
| `legacy_principal` | `Option<Text>` | Immutable unique prior `human:<id>` or `agent:<id>` (migration only). |
| `created_by` | `Option<Text>` | Inviter/creator `actor:<id>` or `"store"`. |
| `created_at_ms` | `Int` | UTC epoch milliseconds. |
| `updated_at_ms` | `Int` | UTC epoch milliseconds. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Indexes: `idx_actors_kind_status(kind, status)`,
`idx_actors_sponsor(sponsor_id)`, `idx_actors_root_sponsor(root_sponsor_id)`,
`idx_actors_handle(handle)` (unique), and
`idx_actors_legacy_principal(legacy_principal)` (unique, non-null).
The atomic last-`Owner` guard (`packages/services/src/rbac/members.rs:352,
415, 1165`) transfers verbatim to `actors`: once `>= 1` active `Owner` exists,
no commit may demote, disable, revoke, or delete the last active
`Sovereign { role: Owner }`.

**Paired `actor:<id>` graph `Node` (collaboration, profile, presence):**

-   **ID:** `actor:<id>` (created atomically with the `actors` row).
-   **Tags:** `["actor", "sovereign" | "delegated"]` (read-only projection of
    `actors.kind`), plus optional package-owned tags (for example `role:lead`,
    `model:<m>`, `runtime:<r>`, `standing`, `ephemeral`, `offline` managed by
    `agent/` and `packages/swarm/`).
-   **Body:** `{ display_name, avatar_blob?, bio?, endpoints[], heartbeat_ms?,
    spec: {}, meta: {} }`. `spec` and `meta` are opaque to `state/store/`.
-   **Presence & lease:** `lease:actor:<id>` (using existing `Lease`
    primitive, `core/src/state/wire.rs:32-39`) and `working_on` edge.
-   **Graph edges:** `sponsored_by` (`actor:<child> -> actor:<sponsor>`)
    replaces `owned_by` (`EDGE_KIND_OWNED_BY`) for graph traversal, while
    `actors.sponsor_id` / `actors.root_sponsor_id` remain authoritative.
-   **Per-actor state:** `state:actor:<id>:<key>` (e.g.
    `state:actor:alice:ui.prefs`), parsed by `parse_actor_state_node_id`
    (`core/src/state/helpers.rs:101`); readable/writable strictly by that
    exact `actor_id` or internal `store`.
-   **Spaces & channels:** Governed uniformly by Scoped State `scope_id`
    (`specs/scoped-state.md`) and `channel_acls`
    (`packages/services/src/rbac.rs:53`), keyed by `actor:<id>`.

**Simplified `CommitCallerAuth` and `ReadAuthContext`:**

-   `CommitCallerAuth` (`core/src/state/wire.rs:855-860`) drops `multi_user`
    and carries `{ is_sovereign: bool, privilege: CommitPrivilege,
    provenance: CommitProvenance, root_sponsor: Option<ActorId>,
    initiating_actor: Option<ActorId>, can_approve_decisions: bool }`.
-   `ReadAuthContext` (`core/src/state/helpers.rs:736-740`) drops `multi_user`
    and replaces `is_human` with `is_sovereign` (plus
    `root_sponsor: Option<ActorId>`).
-   `CommitValidator` executes in a **single pass** with resolved caller auth
    (or fails closed on missing auth), deleting the two-pass retry in
    `core/src/state/seam.rs:1254-1261`.

### 4.3 Monotonic Attenuation & The Single Authority Asymmetry

Define `MAX_DELEGATION_DEPTH: u8 = 8`. For any `Delegated` actor `a`,
effective authority is computed **live** (never cached solely at mint time) by
walking `a -> a.sponsor -> ... -> a.root_sponsor` (at most 9 `O(1)`
`TableGet`s, rejecting cycles, missing rows, or `depth` mismatch):

1.  Every actor on the chain `MUST` satisfy `status == Active` and
    `ceiling.expires_at_ms.is_none_or(|t| now_ms < t)`.
2.  `effective(a) = a.ceiling ∩ effective(a.sponsor) ∩ credential.scopes ∩
    scope_token.scopes`, where intersection takes `min` on `max_auth_scope`,
    `max_provenance`, `max_door_class`, and `expires_at_ms`, logical `AND` on
    `can_delegate`, and set intersection on `read_scopes`, `write_scopes`, and
    `channels` (also intersected with `channel_acls` of every ancestor up to
    `root_sponsor`).
3.  Minting a child `Delegated` actor `c` under parent `p` requires
    `p.effective.can_delegate == true`, `p.depth < MAX_DELEGATION_DEPTH`,
    `c.depth == p.depth + 1`, `c.root_sponsor == p.root_sponsor` (or `p.id` if
    `p` is `Sovereign`), and `c.ceiling <= effective(p)`.

**Six hard `Delegated` prohibitions** (enforced in `state/store/` and
`state/http/`, never solely in UI or `agent/`):

1.  A `Delegated` actor `MUST NOT` approve, answer, resolve, or cast an
    approval vote on any `decision:v1` node (its own or another actor's).
2.  A `Delegated` actor `MUST NOT` create a `Sovereign` actor, create or
    redeem an `Invite`, or mutate any `Sovereign` actor's `actors` row or
    `Credential`s.
3.  A `Delegated` actor `MUST NOT` write or widen `policy:tool_access.rules`,
    `policy:actor:*:permissions`, `policy:scope:*`, `policy:rbac`,
    `channel_acls`, or its own/ancestor's `actors` row. It `MAY` only narrow
    the ceiling of, disable, or revoke a strict `Delegated` descendant it
    sponsors (and revoke that descendant's `ScopedToken` credentials).
4.  A `Delegated` actor `MUST NOT` hold `AuthScope::Owner`,
    `CommitPrivilege::Owner | Admin`, or `CommitProvenance::Directive`. A
    single-use `impd1.` directive token
    (`state/http/src/scoped_tokens.rs:76, 305`) attributes an initiating
    `Sovereign` `Owner`'s instruction provenance to a specific `event_seq`
    turn; it `MUST NOT` elevate the `Delegated` actor's `ActorKind`,
    `CommitPrivilege`, or `can_approve_decisions`.
5.  A `Delegated` actor `MUST NOT` mint any `Credential` except a child
    `ScopedToken` (`impc1.`) or attenuated `ScopeToken` (`st1.*`) bounded
    `<= effective(a)` and `<=` the calling credential's scopes and expiry.
6.  A `Delegated` actor `MUST NOT` read or write any scope or channel outside
    `effective(a.root_sponsor)` (including across multi-hop
    `agent -> sub-agent` chains).

**`decision:v1` routing & quorum:** A `decision:v1` card opened by `Delegated`
actor `a` sets its default approver/wait target to `a.root_sponsor` and
inherits visibility `<= effective(a.root_sponsor)`. Only `a.root_sponsor` (or
an active `Sovereign` `Owner`, or an explicit `Sovereign` quorum when
configured) with `can_approve_decisions == true` may approve it; a peer
`Member` cannot approve another `Member`'s agent's card. Multi-party quorum
counting (`state/store/src/policy.rs:1913`) collapses actors sharing the same
`root_sponsor` to one vote and excludes `Delegated` actors from approval
quorums.

**Sponsor revocation & transfer:** Disabling or revoking a `Sovereign` or
intermediate `Delegated` actor bumps its `epoch`, immediately invalidating all
descendants via live chain checks and SSE fencing
(`state/http/src/auth.rs:2231`). To preserve a shared team agent before an
owner departs, an active `Owner` runs `imp actor transfer <actor> --sponsor
<new-sovereign>` (atomically recomputing `root_sponsor`, `depth`, clamped
`ceiling`, and
incremented `epoch` for `<actor>` and all of its `Delegated` descendants,
rejecting cycles and `depth > 8`).

### 4.4 Uniform `(What, Where, When)` Permission Bindings

`packages/permissions/` (`protocol:permissions@1`,
`packages/permissions/src/lib.rs:1-32`) stays L1-pure and `Store`-free. Today
`PermissionRulesDoc` (`packages/permissions/src/policy.rs:255-262`,
`schema_version = 1`) lives in one global node `policy:tool_access.rules`
(`packages/permissions/src/policy.rs:35`) with no actor/scope matcher.

-   Extend `ScopeMatcher` (`packages/permissions/src/policy.rs:208-220`) with
    `Actor(String)` and `Scope(String)` (bumping
    `PERMISSION_RULES_SCHEMA_VERSION` to `2`, accepting `v1` docs with no
    `Actor`/`Scope` matchers seamlessly).
-   Layer three owner/sponsor-protected policy nodes (all matching existing
    `policy:*` protection, zero `PermissionRule` types in `state/store/`):
    1.  `policy:tool_access.rules` -- Store-wide baseline (`Owner`-only
        writable).
    2.  `policy:scope:<scope_id>:permissions` -- per-Scope slice
        (`Owner`-only writable, matching `ARCHITECTURE.md:21`).
    3.  `policy:actor:<id>:permissions` -- per-Actor slice (bare `<id>`,
        matching `actor:<id>`, e.g. `policy:actor:alice:permissions`;
        writable by
        `Owner`, or by `a.root_sponsor` when `a` is `Delegated` and
        `root_sponsor` is active `Sovereign`; never writable by `a` itself if
        `Delegated`, and never writable by a non-`Owner` `Member` on their own
        node).
-   **Evaluation order (deny-wins + sponsor cap):** For actor `a`, evaluate
    `[store_baseline, scope_policy, policy(root_sponsor), ...,
    policy(sponsor), policy(a)]` against `effective(a).ceiling`. Any matching
    `RuleEffect::Deny` wins. A `RuleEffect::Allow` in `policy(a)` takes effect
    only if the request is within `effective(a).ceiling` (including
    `max_door_class`) and, when `root_sponsor` is a non-`Owner` `Member`, is
    also permitted under `root_sponsor`'s own rules (so a `Member` cannot
    grant their agent `ActionMatcher::Any` or `OneWay` past their own
    authority).
-   Rename `AgentPermissionPolicy` (`packages/permissions/src/policy.rs:141`)
    to `AutonomyPolicy` and `EVENT_PERMISSION_AUTO_ALLOWED`
    (`packages/permissions/src/policy.rs:18`) from
    `"agents.permission_auto_allowed"` to `"permissions.auto_allowed"`.

### 4.5 Decoupled `Credential` & `Invite` Model

**Non-secret `actor_credentials` ORM table (`Store`, versioned, protected,
readable only by `Owner` or owning `actor_id` / `root_sponsor`, zero secrets
or token hashes):**

```text
actor_credentials(
  credential_id   TEXT PK,        -- "cred_<id>" (or device_id/token_id)
  actor_id        TEXT NOT NULL,  -- FK -> actors.actor_id
  kind            TEXT NOT NULL,  -- CredentialKind snake_case
  label           TEXT,           -- <= 128 chars
  issuer          TEXT,           -- OIDC iss / "tailscale" / "proxy" / NULL
  subject         TEXT,           -- OIDC sub / ts login / pubkey fp / NULL
  scopes_json     TEXT NOT NULL,  -- CredentialScopes JSON
  created_by      TEXT NOT NULL,  -- actor:<id> or "store"
  created_at_ms   INT  NOT NULL,
  expires_at_ms   INT,
  revoked_at_ms   INT,
  revoke_reason   TEXT
)
-- Indexes: (actor_id, revoked_at_ms), unique non-null (kind, issuer, subject)
```

All secret verifiers (domain-separated SHA-256 digests, refresh-token hashes,
retired refresh hashes, session cookies, HMAC secrets, `consumed_wt1`, invite
hashes, and `last_used_at_ms`) remain strictly inside `0700` `<auth_dir>/`
(`0600` files, verified by `validate_auth_dir_outside_stores` at
`state/http/src/invites.rs:148`). Revocation in **either** `actor_credentials`
or `<auth_dir>/` fails closed immediately.

**`CredentialKind` grounded in the live repository:**

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| `CredentialKind` | Status | Allowed `ActorKind` | Existing repo backing |
|---|---|---|---|
| `LoopbackSession` | Implemented | `Sovereign` (`Owner`, `S = 1`) | `imp/src/supervise.rs:37, 198`, `imp/src/store_server.rs:2673-2678` (`auto_bearer`) |
| `PairedDevice` | Implemented | `Sovereign` | `state/http/src/device_auth.rs:40, 615` (`devices.db`, QR/short-code/cloud-bootstrap, `imp_ui_session`/`imp_ui_device`) |
| `Oidc` | Implemented | `Sovereign` | `state/http/src/oidc.rs:159`, `state/http/src/config.rs:378` (PKCE `S256`; immutable `(iss, sub)`) |
| `Tailscale` | Implemented | `Sovereign` | `state/http/src/tailscale.rs:1742, 2123`, `state/http/src/config.rs:598` (Serve Unix socket WhoIs) |
| `TrustedProxy` | Implemented | `Sovereign` | `state/http/src/config.rs:527` (`ProxyAuthConfig` verified header) |
| `ScopedToken` | Implemented | `Sovereign` or `Delegated` | `state/http/src/scoped_tokens.rs:57, 73-75` (`imps1.`/`impc1.`/`impr1.`), `state/http/src/auth.rs:510, 666` (`HmacTokenAuthBackend`/`DigestTokenAuthBackend`), `agent/src/mcp_external/auth.rs:28-30` (`imp_mcp_`) |
| `ScopeToken` | Implemented | `Sovereign` or `Delegated` | `state/store/src/policy/tokens.rs:372, 589` (`st1.*`), `state/http/src/scopes.rs` |
| `Ed25519Key` | Reserved (future) | `Delegated` or `Sovereign` | Not in `state/http/` or root `Cargo.toml` (only `hmac`, `sha2`, `p256`, `subtle`, `zeroize`, `base64` at `Cargo.toml:84-131`); requires separate dep-budget approval (or `p256` ECDSA). |
| `Passkey` (WebAuthn) | Reserved (future) | `Sovereign` | Not implemented (`0` `webauthn` hits; `1` unrelated keyword filter at `packages/computer/src/host/scope.rs:330`). Deferred past Phases 1--4. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Derived short-lived tokens `impd1.` (single-use wake directive,
`state/http/src/scoped_tokens.rs:76, 305`) and `impx1.` (audience-bound
capability exchange, `state/http/src/auth_exchange.rs:36`) are not standing
`Credential` rows and retain their existing isolated signing domains.

**Uniform resolution output** (replaces `AuthenticatedIdentity`'s six boolean
flags at `state/http/src/auth.rs:296-315` and `DeviceScope::Owner` at
`state/http/src/device_auth.rs:107`):

```rust
pub struct CredentialScopes {
    pub auth_scope: AuthScope,
    pub mode: TokenAccessMode,
    pub read_scopes: Option<BTreeSet<String>>,
    pub write_scopes: Option<BTreeSet<String>>,
}

pub struct ResolvedAuth {
    pub actor_id: ActorId,
    pub credential_id: CredentialId,
    pub credential_kind: CredentialKind,
    pub scopes: CredentialScopes,
    pub transport: AuthTransport,
    pub session_id: Option<String>,
    pub expires_at_ms: Option<i64>,
    pub pinned_store_uid: Option<String>,
    pub viewer_acl_tag: Option<String>,
    pub read_authorizer: Option<Arc<dyn ReadAuthorizer>>,
}
```

**`Invite` schema (reusing `state/http/src/invites.rs`):** Keep
`<auth_dir>/invites.db` (`INVITES_DB_FILENAME`, `state/http/src/invites.rs:45`,
`impi1.` prefix, `DOMAIN_INVITE = b"imp-store-invite-v1:"`,
`InviteRecord` at `state/http/src/invites.rs:358-378`). Update `InviteRecord`
(v2) to store `role: SovereignRole`, `is_admin: bool`,
`ceiling: Option<ActorCeiling>` (for guest invites),
`bound_actor_id: Option<ActorId>` (replacing `bound_principal`), and
`created_by: ActorId`, defaulting `max_uses = 1` and short-lived TTL (e.g.
`24h` default for `imp actor invite`, capped at `MAX_INVITE_TTL_SECS`).
Redemption (`POST /api/v1/invites/redeem`) atomically (1) consumes the invite
under `.invites.db.lock`, (2) commits `actors` (`Sovereign`) + `actor:<id>`
node + `actor_credentials` row in one Store CAS batch, and (3) mints the
attached `Credential` (`PairedDevice`, `Oidc`, `Tailscale`, or `ScopedToken`)
in `<auth_dir>/` -- rolling back the invite consumption on Store conflict,
with **zero** mode switch. Only `Owner` may mint `Owner` or `is_admin`
invites; `is_admin` `Member`s may mint non-admin `Member` invites; `Delegated`
actors are always rejected (`403`).

### 4.6 Lifecycle, CLI & HTTP API

All commands never accept raw secrets in `argv` (use `--*-env`, `--stdin`, or
one-time stdout/QR output, matching `imp/src/cli/mod.rs:521`):

-   `imp up` (`S = 0 -> 1` bootstrap): Seeds `actor:<handle>` (from
    `[ui].user_name` or `actor:owner` when unset) as `Sovereign { Owner }`,
    mints its `LoopbackSession` credential in `run/store_auth.toml` /
    `auth_dir`, and registers `actor:lead` (`Delegated { sponsor: <owner> }`)
    when a provider is configured (preserving the lazy zero-provider rule in
    `imp/src/supervise/triad.rs:1386`).
-   `imp pair [--actor <id>] [--scope full|peer|read_only] [--list|--revoke
    <cred_id>|--revoke-all]`: Attaches a `PairedDevice` credential to an
    existing `Sovereign` actor (defaults to the sole `Owner` when `S = 1`;
    requires `--actor` when `S > 1`). Calls
    `impromptu_store_http::DeviceAuthStore` directly (removing the
    `UiBackend::pair_*` detour).
-   `imp actor` (new `EngineCommand::Actor` in `imp/src/cli/mod.rs:757`):
    -   `imp actor list [--kind all|sovereign|delegated] [--status ...]`
    -   `imp actor get <actor_id>`
    -   `imp actor invite [--role owner|member] [--admin] [--guest] [--handle
        <h>] [--ttl <secs>] [--max-uses 1] [--qr]` (reuses existing QR encoder
        and `POST /api/v1/invites`).
    -   `imp actor create <handle> --sponsor <actor_id> [--read-scope <s>...]
        [--write-scope <s>...] [--channel <c>...] [--max-door
        read|two_way|one_way] [--can-delegate] [--ttl <secs>] [--mint-token]`
        (creates a `Delegated` actor + optional `ScopedToken` credential).
    -   `imp actor disable <actor_id>` / `imp actor enable <actor_id>`
    -   `imp actor revoke <actor_id> [--reason <text>]` (terminal; cascades to
        credentials and active SSE streams; respects last-`Owner` guard).
    -   `imp actor transfer <actor_id> --sponsor <sovereign_id>` (`Owner`-only
        re-sponsorship of a `Delegated` actor).
    -   `imp actor cred list|mint|revoke <actor_id> [...]`
-   `imp state seed [--owner <actor_id>]`: Drops `--multi-user`
    (`imp/src/store_cli.rs:37-38`); `--owner` works directly for any `N`.
-   **HTTP routes (`state/http/src/server.rs:702-761`):** Keep existing
    `/api/auth/{status,pair/*,token,session,logout,oidc/*}`,
    `/api/v1/invites*`, `/api/v1/tokens*`, `/api/v1/auth/exchange`, and
    `/api/v1/scopes*`; add `/api/v1/actors`, `/api/v1/actors/{id}`,
    `/api/v1/actors/{id}/{disable,enable,revoke,transfer}`, and
    `/api/v1/actors/{id}/credentials[/{cred_id}]`; retire
    `/api/v1/members/{principal}/revoke` (`state/http/src/server.rs:750`) and
    alias-free migrate `/api/auth/devices*` callers onto
    `/api/v1/actors/{id}/credentials*` (keeping `/api/auth/devices*` only if
    needed during iOS release cutover, deleted in Phase 4).

### 4.7 Package Boundary (`agent/` Stays a Package)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Crate | Layer | Owns after migration | Must NOT contain |
|---|---|---|---|
| `core/` (protected, `<= 16,000` LOC) | L0 | Pure wire types: `ActorId`, `ActorKind`, `SovereignRole`, `ActorStatus`, `ActorCeiling`, `StoreRoster`, `Handle`, `CommitCallerAuth`, `ReadAuthContext`, `Protocol`. Net-negative/neutral LOC after deleting `PolicyTenancyMode` and `multi_user` helpers. | SQLite, HTTP, credentials/secrets, LLM/agent-loop/runtime types. |
| `state/store/` | L2 | `actors` & `actor_credentials` schema/guards, `migrate_v5_unified_actors`, live sponsor-chain attenuation, last-`Owner` guard, `ScopeToken` (`st1.*`), `PolicyRbacDoc` evaluation. | `PermissionRule`, LLM/model/session/runtime logic, token digests. |
| `state/http/` | L3 | `AuthBackend` -> `ResolvedAuth`, `0700` `auth_dir` verifiers (`devices.db`, `scoped_tokens.db`, `invites.db`), OIDC/Tailscale/Proxy, `/api/v1/actors*`, SSE revocation fence. | Agent-loop or UI code. |
| `packages/permissions/` | L2 (L1-pure) | `(What, Where, When)` `PermissionRule`, `AutonomyPolicy`, deny-wins multi-layer evaluator, OS sandbox, `PermissionsProtocol`. | Store I/O, `reqwest`, `auth_dir`. |
| `agent/` (`impromptu_agents`) | L2 (package; `ARCHITECTURE.md:144`) | Peer-agent coordinator, `agent_runtime = 1` wire, sessions, `InboxBroker` (routing `decision:v1` to `root_sponsor`), MCP bridge, `UsageBridge`, `spec`/`meta` runtime payloads. | Custom tenancy modes, standalone unlinked token authority, edits to `actors` authority rules. |
| `packages/swarm/` | L3 | Spawning (calling `Actor` create + child `ScopedToken`), `ActorBridge`, `AgentTypeId`, role pools, wakes, `working_on`, `actor:<id>` profile projection. | Duplicate tenancy probes or revocation-tag lists. |
| `imp/` (protected) | L4 | `imp up` bootstrap, HTTP-edge `LoopbackSession` `auto_bearer`, `imp pair`, `imp actor`, `imp state seed`. | Store-level `multi_user` flags or `IMP_MULTI_USER`. |
| `clients/web/` | L4 | Stateless static PWA host, UI components, `sovereign_actors.len() > 1` disclosure, unified Actors directory (with `packages/workbench/ui/`). | Duplicate `DeviceAuthStore` (`clients/web/src/device_auth.rs` deleted). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Implementation phases touching `core/` or `imp/` require explicit owner
approval (`IMPROMPTU_OWNER_APPROVED_CORE=1`, `AGENTS.md:21-22`).

--------------------------------------------------------------------------------

## 5. Seamless Existing-Store Migration (`migrate_v5_unified_actors`)

### 5.1 Pre-Migration State Matrix

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Existing Store state | `store_members` | Legacy `store:meta` shared? | Migration outcome |
|---|---|---|---|
| Fresh local `imp up` | absent | absent | Create `actors` + `actor_credentials`; `imp up` bootstraps `S = 1` `Sovereign { Owner }`. |
| Existing solo `store.db` | absent or empty | `false` / absent (and `store_meta['tenancy_migration_version']` unset) | Seed `actor:owner` (`legacy_principal = "human:owner"`, `Sovereign { Owner }`, `Active`) -- or configured `policy:rbac.tenancy.owner` if set to a distinct `human:<x>`. Migrate `human:owner` node, `state:human:owner:*`, and all `agent:*` nodes (`sponsor = <owner>`). |
| Existing populated shared Store | `>= 1` row | `true` or `false` | Migrate every `store_members` row to `actors` per Section 4.2. **MUST NOT** auto-seed `human:owner` as `Owner`; any stray `human:owner` node stays unrostered/unprivileged. |
| Existing empty-roster shared/cloud Store | absent or empty | `true` (any of the 5 encodings), or `store_meta['tenancy_migration_version'] == '1'` | Leave `actors` at `S = 0` (unclaimed). **MUST NOT** auto-seed `actor:owner`; awaits first-owner CAS claim. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 5.2 Deterministic ID Mapping & Collision Resolution

1.  Every `human:<id>` (from `store_members` and `human:*` actor nodes,
    lowercased) maps first to `actor:<id>` (e.g. `human:owner -> actor:owner`,
    `human:alice -> actor:alice`). On a populated shared Store, a `human:*`
    node absent from `store_members` is **never** inserted as an `Active`
    `Sovereign` row in `actors` (it stays unrostered/unprivileged, matching
    Section 5.1). If two `human:*` IDs differ only in ASCII case, break ties
    deterministically (`store_members` row first, then exact-lowercase, then
    lexicographic order), assigning `actor:<id>-<n>` (`n = 2, 3, ...`) to
    later entries.
2.  Every `agent:<id>` (sorted lexicographically) maps to `actor:<id>` if
    unoccupied; if a `human:<id>` already claimed `actor:<id>`, it maps to
    `actor:agent-<id>` (and `actor:agent-<id>-<n>` for `n = 2, 3, ...` if
    still occupied). Any pre-existing `nodes.id` already starting with
    `actor:<id>` (see Section 6.1) is reserved before mapping to avoid a
    `nodes.id` primary-key collision (merging only when it represents the
    same migrated actor with higher `updated_at`, otherwise renaming the
    incoming ID with the `-<n>` suffix).
3.  Every migrated row records its exact prior string in
    `actors.legacy_principal` (unique index).
4.  **Sponsor resolution for migrated `agent:<id>`:**
    -   Direct `owned_by -> human:<x>` edge wins (`sponsor = map(human:<x>)`).
    -   Else `agent:<owner>--<name>` (`OWNER_HANDLE_DELIM`,
        `core/src/state/seam.rs:56`) resolves `sponsor = map(human:<owner>)`.
        If `human:<owner>` is absent from `actors`, insert the agent as
        `Disabled` with `sponsor` pointing to a `Revoked` placeholder (never
        an active owner) until an `Owner` explicitly runs
        `imp actor transfer`.
    -   Else (unprefixed team agent, e.g. `agent:lead`): assign the sole
        active `Owner` (when `S = 1`) or the earliest-joined active `Owner` by
        `(created_at_ms, actor_id)` (when `S > 1`, recording
        `meta.migrated_team_agent = true` on its node). If `0` active `Owner`s
        exist, attach to a `Revoked` placeholder `Sovereign` (excluded from
        `S`, preserving `S = 0` and `sponsor_id NOT NULL`) and mark the agent
        `Disabled` (fail-closed) pending transfer.
    -   Status precedence when combining `store_members.status`, all 7 legacy
        revocation tags, and `node.deleted`: `Revoked > Disabled > Active`.

### 5.3 Transactional, Idempotent Boot-Time Steps

SQLite runs `migrate_v5_unified_actors` inside a single
`TransactionBehavior::Immediate` transaction (matching
`migrate_v3_tags_and_actors` at `state/store/src/sqlite.rs:1055` and
`migrate_v4_sync_and_dedupe` at `state/store/src/sqlite.rs:1451`). PostgreSQL
runs the equivalent inside its advisory-locked `migrate()`
(`state/postgres/src/backend.rs:477`), bumping `POSTGRES_SCHEMA_VERSION` and
`min_reader_schema_version` (`state/postgres/src/schema.rs:13, 19`).

1.  Check `store_meta['actors_migration_version'] == '1'`; if set, return
    immediately (`O(1)` no-op).
2.  If opened read-only and unmigrated, fail closed with an actionable error
    (never silently mutate or run dual-mode fallback).
3.  Create `actors` and `actor_credentials` tables and indexes.
4.  Classify the Store using Section 5.1 (inspecting `store_members`,
    `store_meta['tenancy_migration_version']`, and all 5 legacy `store:meta`
    encodings before stripping them; when `tenancy_migration_version == '1'`,
    an empty `store_members` always stays `S = 0`).
5.  Build the deterministic `legacy_principal -> actor_id` map (Section 5.2)
    and insert `actors` rows (plus `actor_credentials` rows for non-null
    `store_members.(external_iss, external_sub)` as `Oidc` and
    `store:tailscale_owner_pin` at `state/http/src/tailscale.rs:55` as
    `Tailscale`).
6.  Rewrite structured principal columns (mirroring
    `state/store/src/sqlite.rs:1415-1438`): actor `nodes.id`, `nodes.owner`,
    `node_tag_index.{node_id, source}`, structured principal tags
    (`waiting:*`, `stub_wait:*`, `spawned_by:*`), `edges.{src, dst}` (and
    `owned_by` -> `sponsored_by`), `events.{actor, target}`,
    `op_dedupe.caller`, and principal columns in `channel_acls`, `elevations`,
    `tool_grants`, `ui_read_markers`, and `message_reactions`.
7.  Migrate `state:human:*` and `state:agent:*` nodes per Section 5.4.
8.  Migrate `policy:rbac`, `policy:node_rules`, `policy:tool_access.rules`
    (`created_by`), open/answered `decision:v1` authoritative fields
    (`answered_by`, `resolved_by`, `eligible`), `store:meta`, and delete
    `store:tailscale_owner_pin` per Section 5.5. Leave arbitrary historical
    free-form JSON prose/payloads untouched; readers resolve prior IDs via
    `actors.legacy_principal`.
9.  Drop `store_members` (and its `__table_spec__:store_members` /
    `table_rev:store_members` entries) after asserting row-count parity.
10. Set `store_meta['actors_migration_version'] = '1'`, call
    `bump_schema_version_conn` (`state/store/src/sqlite.rs:878`), and commit.

### 5.4 `state:human:owner:*` Split (Personal vs Store-Wide)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Legacy node ID | Target node ID | Conflict / merge rule when target exists |
|---|---|---|
| `state:human:<id>:ui.prefs` (and other personal keys) | `state:actor:<mapped>:<key>` | Higher `updated_at` wins; keep target tags/owner = `actor:<mapped>`. |
| `state:agent:<id>:<key>` | `state:actor:<mapped>:<key>` | Higher `updated_at` wins; owner = `actor:<mapped>`. |
| `state:human:owner:swarm.task_dispatch.pause` | `policy:swarm.task_dispatch.pause` (`packages/swarm/src/task_dispatch.rs:128`) | Fail-safe **OR**: if either is paused, result stays paused. |
| `state:human:owner:swarm.pool.stopped` (`packages/swarm/src/role_pool.rs:66`) | `policy:swarm.pool.stopped` (`Owner`/`Admin`-writable latch, per `packages/swarm/src/task_dispatch.rs:127`) | Fail-safe **union** of stopped pool entries. |
| `state:human:owner:swarm.task_dispatch.state` | `state:store:swarm.task_dispatch.state` | Non-empty target wins if newer `updated_at`; else copy legacy. |
| `state:human:owner:flywheel.merge_train.state` | `state:store:flywheel.merge_train.state` | Non-empty target wins if newer `updated_at`; else copy legacy. |
| `state:human:owner:flywheel.promote_train.state` | `state:store:flywheel.promote_train.state` | Non-empty target wins if newer `updated_at`; else copy legacy. |
| `state:human:owner:flywheel.ui_lane.state` | `state:store:flywheel.ui_lane.state` | Non-empty target wins if newer `updated_at`; else copy legacy. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 5.5 Policy & Metadata Node Migration (`deny_unknown_fields`)

Because `PolicyRbacDoc` uses `#[serde(deny_unknown_fields)]`
(`state/store/src/policy/model.rs:222`), step 8 `MUST` rewrite persisted
`policy:*` nodes before the new runtime deserializes them:

-   `policy:rbac`: strip `enforce_owner_only_in_multi_user` (and
    `revoked_tags` at `state/store/src/policy/model.rs:243` when removed in
    Phase 2); rewrite
    `members_table: "store_members"` -> `"actors"`; rewrite
    `tenancy: { mode: "single_user", owner }` ->
    `roster: { owners: [map(owner)], members: {} }` and
    `tenancy: { mode: "multi_user", owners, members }` ->
    `roster: { owners, members }`; rename `node_id_prefix_rules["state:human:"]`
    to `"state:actor:"`.
-   `policy:node_rules`: rewrite `id_prefixes` entry `"state:human:"`
    (`imp/src/store_seed.rs:1043`) to `"state:actor:"`.
-   `store:meta`: remove body keys `multi_user`, `tenancy`, and `profile` and
    tag `mode:multi-user`, preserving all unrelated fields and tags (and never
    touching `store_meta['store_uid']`).
-   `store:tailscale_owner_pin`: convert `(owner_login, principal,
    claimed_at_ms)` (`state/http/src/tailscale.rs:2123-2127`) into an
    `actor_credentials` row (`kind = "tailscale"`, `issuer = "tailscale"`,
    `subject = owner_login`), then delete the node.

### 5.6 `auth_dir` & Sidecar Credential Migration (Zero Re-Pairing)

On server startup, after the Store migration commits, each sidecar file
upgrades atomically (lock file + `0600` temp file + `rename`) using the
Store's `legacy_principal -> actor_id` map, **preserving every existing
SHA-256 token digest** so paired iOS and browser devices stay signed in:

-   `<auth_dir>/devices.db` (v1 -> v2, `state/http/src/device_auth.rs:40,
    615`): rewrite `DeviceRecord.principal` -> `actor_id`, normalize
    `DeviceScope::Owner` -> `DeviceScope::Full`, and upsert matching
    non-secret `actor_credentials` rows (`kind = "paired_device"`). Any record
    whose `principal` has no `actors` row (e.g. `human:owner` against a
    previously shared Store) is marked revoked and fails closed (`403`).
-   `<auth_dir>/scoped_tokens.db` (v1 -> v2,
    `state/http/src/scoped_tokens.rs:57, 271-339`): rewrite
    `member_principal`, `principal`, `controller`, `agent_principal`,
    `initiating_principal`, and `member_epochs` keys to `actor_id`; keep all
    `imps1.`/`impc1.`/`impr1.`/`impd1.` hashes and `consumed_wt1`.
-   `<auth_dir>/invites.db` (v1 -> v2, `state/http/src/invites.rs:45,
    358-378`): rewrite `role` (`admin`/`guest` -> `member` + `is_admin` /
    `GUEST_CEILING`), `bound_principal` -> `bound_actor_id`, and `created_by`.
-   `run/store_auth.toml` (`imp/src/supervise.rs:198, 592-593`): rewrite
    managed `human:owner` / `agent:lead` entries to the resolved `actor_id`s.
-   `mcp-agents.toml` (`agent/src/mcp_external/auth.rs:28-30`): import each
    `imp_mcp_` digest into `<auth_dir>/` as a `ScopedToken` credential
    attached to its `Delegated` `actor_id` (preserving existing client tokens)
    and retire the standalone registry file once imported.

### 5.7 Client Cache, Outbox & Rollback Safety

-   Offline cache partition keys (`packages/workbench/ui/offline_cache.ts:402`,
    `clients/mobile/src/registry.ts:112`,
    `clients/mobile/ios/Sources/ImpromptuIOSCore/InstanceRegistry.swift:32`)
    switch from `human:<user>` / `human:owner` to `actor_id`. Before dropping
    the old cache key, clients inspect any queued offline outbox mutations
    under the prior `legacy_principal` hash (returned once on
    `GET /api/auth/status`) and replay/re-key them under `actor_id` so drafts
    are never orphaned; read-through cache entries simply re-sync cleanly on
    the bumped `schema_version`.
-   Before running `migrate_v5_unified_actors` on an on-disk SQLite file,
    `imp` creates a one-time `store.db.pre-v5.bak` copy (mode `0600`, skipped
    if already present or in-memory) and writes `*.pre-v2.bak` inside
    `<auth_dir>/` so operators can roll back cleanly if downgrading binaries.
    Any mid-migration error rolls back the `IMMEDIATE` transaction cleanly.

--------------------------------------------------------------------------------

## 6. Verified Live-HEAD Codebase Inventory

### 6.1 OSS Occurrence Summary

Counts cover all OSS-exported files (excluding `specs/`, generated `dist/`,
`target/`, `www/`, `bundle/`, and non-exported build/metadata files), split
into production code (`prod`), inline `#[cfg(test)] mod` blocks (`inl`),
dedicated test/fuzz/eval files (`test`), and non-spec Markdown (`doc`).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Pattern | Total (L/F) | Prod (L/F) | Inline test (L/F) | Test (L/F) | Doc (L/F) | `specs/` (L) |
|---|---:|---:|---:|---:|---:|---:|
| `single_user` | 267 / 66 | 52 / 19 | 24 / 11 | 191 / 39 | 0 / 0 | 2 |
| `SingleUser` | 430 / 108 | 56 / 28 | 38 / 18 | 336 / 70 | 0 / 0 | 26 |
| `multi_user` | 2,500 / 204 | 1,179 / 117 | 200 / 40 | 1,120 / 80 | 1 / 1 | 13 |
| `MultiUser` | 503 / 104 | 158 / 48 | 54 / 18 | 290 / 50 | 1 / 1 | 52 |
| `PolicyTenancyMode` | 33 / 13 | 19 / 7 | 1 / 1 | 13 / 6 | 0 / 0 | 3 |
| `\bTenancyMode\b` | 398 / 38 | 169 / 19 | 37 / 11 | 191 / 15 | 1 / 1 | 27 |
| `is_effective_multi_user_state` | 18 / 7 | 18 / 7 | 0 / 0 | 0 / 0 | 0 / 0 | 0 |
| `allows_legacy_default_human_owner` | 4 / 2 | 4 / 2 | 0 / 0 | 0 / 0 | 0 / 0 | 0 |
| `DEFAULT_HUMAN_PRINCIPAL` | 590 / 110 | 253 / 77 | 44 / 7 | 292 / 30 | 1 / 1 | 10 |
| `human:owner` | 3,243 / 298 | 118 / 60 | 297 / 54 | 2,825 / 188 | 3 / 3 | 51 |
| `state:human:` | 186 / 45 | 31 / 14 | 17 / 7 | 138 / 27 | 0 / 0 | 4 |
| `store:meta` | 666 / 97 | 63 / 31 | 105 / 24 | 497 / 48 | 1 / 1 | 5 |
| `store:meta.multi_user` (literal) | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 | 0 |
| `ctx.auth.multi_user` | 23 / 14 | 17 / 9 | 0 / 0 | 6 / 5 | 0 / 0 | 0 |
| `auth.multi_user` | 42 / 25 | 28 / 18 | 0 / 0 | 14 / 7 | 0 / 0 | 0 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Note: `multiUser` and `singleUser` (camelCase) have `0` hits. `human:` and
`agent:` appear on 16,417 lines (609 files) and 13,163 lines (767 files)
respectively. The closed-quote literal `"actor:"` appears on `0` lines,
though interpolated/regex `actor:<id>` prefixes already appear in
`packages/swarm/src/chat_digest.rs:262`,
`packages/swarm/src/task_dispatch.rs:17465`,
`packages/swarm/ui/swarm_direct.ts:1265`, and
`packages/swarm/ui/swarm_aux.ts:968, 976, 1117, 1286` (plus `lease:actor:`
at `packages/swarm/ui/role_pool.ts:1125`). Literal
`store:meta.multi_user` has `0` hits because `store:meta` is accessed as a
JSON node body (`core/src/state/seam.rs:1300-1305`,
`state/store/src/store.rs:1012-1031`, `state/http/src/auth.rs:2046-2056`).
`packages/permissions/` has `0` production hits (only inline test
`packages/permissions/src/policy.rs:3926` and
`packages/permissions/tests/policy_test.rs:40`). Complete `file:line` tables
for every symbol above live in Appendix A.

### 6.2 Per-Crate Production Matrix

Columns: `su` = `single_user`, `SU` = `SingleUser`, `mu` = `multi_user`,
`MU` = `MultiUser`, `PTM` = `PolicyTenancyMode`, `TM` = `TenancyMode`,
`DHP` = `DEFAULT_HUMAN_PRINCIPAL`, `ho` = `human:owner`, `sm` = `store:meta`.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Crate / subtree | `su` | `SU` | `mu` | `MU` | `PTM` | `TM` | `DHP` | `ho` | `sm` |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `agent` | 0 | 0 | 0 | 0 | 0 | 0 | 4 | 0 | 0 |
| `clients/mobile` | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 6 | 0 |
| `clients/web` | 0 | 1 | 0 | 1 | 0 | 0 | 0 | 2 | 0 |
| `core` | 2 | 2 | 43 | 8 | 7 | 0 | 16 | 1 | 10 |
| `imp` | 3 | 2 | 104 | 5 | 0 | 10 | 21 | 12 | 3 |
| `packages/automations` | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 |
| `packages/computer` | 0 | 1 | 22 | 1 | 0 | 0 | 4 | 2 | 0 |
| `packages/cos` | 0 | 0 | 3 | 0 | 0 | 0 | 3 | 0 | 0 |
| `packages/diff` | 0 | 0 | 6 | 0 | 0 | 0 | 4 | 1 | 0 |
| `packages/flywheel` | 25 | 3 | 97 | 5 | 0 | 0 | 16 | 21 | 0 |
| `packages/flywheel/ui` | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 8 | 0 |
| `packages/knowledge` | 8 | 5 | 10 | 6 | 0 | 0 | 3 | 1 | 0 |
| `packages/media` | 0 | 0 | 1 | 0 | 0 | 0 | 2 | 0 | 0 |
| `packages/permissions` | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| `packages/services` | 10 | 19 | 227 | 87 | 0 | 156 | 50 | 7 | 10 |
| `packages/skills` | 0 | 0 | 7 | 0 | 0 | 0 | 5 | 2 | 1 |
| `packages/swarm` | 2 | 9 | 233 | 18 | 0 | 2 | 55 | 22 | 7 |
| `packages/swarm/ui` | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 16 | 0 |
| `packages/tasks` | 0 | 0 | 27 | 1 | 0 | 1 | 14 | 0 | 1 |
| `packages/tasks/ui` | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 |
| `packages/telemetry` | 0 | 0 | 2 | 0 | 0 | 0 | 0 | 0 | 0 |
| `packages/views` | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 1 |
| `packages/views/ui` | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 9 | 0 |
| `packages/workbench/ui` | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 |
| `state/http` | 0 | 0 | 124 | 12 | 0 | 0 | 4 | 1 | 0 |
| `state/postgres` | 0 | 0 | 31 | 0 | 0 | 0 | 8 | 0 | 2 |
| `state/store` | 2 | 14 | 241 | 14 | 12 | 0 | 44 | 4 | 27 |
| `tools/ci` | 0 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 6.3 Non-Spec Markdown & `store_members` UI Touchpoints

-   Non-spec Markdown: `state/store/skills/store/SKILL.md:54`,
    `packages/services/README.md:43`,
    `packages/flywheel/skills/flywheel/references/store.md:75`,
    `packages/flywheel/skills/flywheel/references/kernel.md:313`,
    `packages/flywheel/README.md:101, 104`,
    `clients/web/skills/construct-view/references/grammar-and-lifecycle.md:397`.
-   UI `store_members` references (non-test):
    `clients/web/components/frame_commit.ts:51, 55`,
    `clients/web/shell/direct_store_fallback.ts:1343, 1418, 1481, 1563, 1597`,
    `clients/web/src/frame.rs:2455, 2747` (plus inline test lines
    `4609-4626, 4847`), `packages/tasks/ui/index.ts:8987, 9244`,
    `packages/workbench/ui/spaces_settings.ts:644, 676, 685`.
-   `agent/` & `packages/permissions/` identity touchpoints:
    `agent/src/mcp_bridge.rs:44`, `agent/src/mcp_tools_lead.rs:974`,
    `agent/src/standing.rs:34, 2816`,
    `agent/src/inbox_broker.rs:1541, 1717, 2195-2196, 2395`
    (`is_human_principal` checks on `decision:v1`),
    `agent/src/mcp_external/auth.rs:28-30`,
    `agent/src/mcp_external/tools.rs:83, 442`,
    `packages/permissions/src/policy.rs:18, 35, 141, 208-262`.

### 6.4 Separate Identity, Account, Pairing & Credential Stores (11)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| # | Store / mechanism | Location | Subjects | Unified target |
|---:|---|---|---|---|
| 1 | `store_members` ORM table (incl. 1:1 `external_iss`/`external_sub`) | `packages/services/src/rbac/members.rs:121-142` | Humans only | `actors` + `actor_credentials` (`Oidc`) |
| 2 | `actor` graph nodes (`human:<id>` / `agent:<id>`) | `packages/swarm/src/actors.rs:22-39, 398-416` | Humans & agents | `actor:<id>` profile/presence node (non-authoritative) |
| 3 | `owned_by` edge + `agent:<owner>--<name>` + `spawned_by:` tag | `core/src/state/approval.rs:34, 346`, `core/src/state/seam.rs:56, 1291`, `packages/swarm/src/actors.rs:38` | Agents only | `actors.{sponsor_id, root_sponsor_id, depth}` + `sponsored_by` edge |
| 4 | `store:tailscale_owner_pin` node | `state/http/src/tailscale.rs:55, 2123-2127` | First owner only | `actor_credentials` (`Tailscale`) |
| 5 | `<auth_dir>/devices.db` (plus duplicate in `clients/web/`) | `state/http/src/device_auth.rs:40, 615`, `clients/web/src/device_auth.rs:1` (2,194 LOC) | Paired devices | Single `state/http` verifier + `actor_credentials` (`PairedDevice`) |
| 6 | `<auth_dir>/scoped_tokens.db` (`imps1.`/`impc1.`/`impr1.`/`impd1.`) | `state/http/src/scoped_tokens.rs:57, 73-76, 265-339` | Split `HumanAccess` / `ChildAgentAccess` | `actor_credentials` (`ScopedToken`) + derived `impd1.` |
| 7 | `<auth_dir>/invites.db` (`impi1.`) | `state/http/src/invites.rs:45, 358-378` | Human invites | `InviteRecord` v2 -> atomic `Sovereign` `Actor` + `Credential` |
| 8 | `run/store_auth.toml` + `IMP_SUPERVISOR_OWNER_TOKEN` + `Hmac`/`Digest` | `imp/src/supervise.rs:37, 198, 506-511, 592-593`, `state/http/src/auth.rs:510, 666` | Hardcoded `human:owner` + `agent:lead` | `LoopbackSession` + `ScopedToken` bound to `actor_id` |
| 9 | OOP HMAC tokens, `st1.*` `ScopeToken`, `impx1.` exchange | `state/store/src/policy/tokens.rs:372, 589`, `state/http/src/auth_exchange.rs:36` | Any principal | `ScopeToken` (`st1.*`) + derived `impx1.` |
| 10 | `mcp-agents.toml` (`imp_mcp_`) | `agent/src/mcp_external/auth.rs:28-30` | External MCP agents | Imported into `<auth_dir>/` as `ScopedToken` |
| 11 | OIDC PKCE, Tailscale WhoIs, `ProxyAuthConfig` | `state/http/src/oidc.rs:159`, `state/http/src/tailscale.rs:1742`, `state/http/src/config.rs:527` | Humans (SSO) | `Oidc`, `Tailscale`, `TrustedProxy` -> `ResolvedAuth` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 6.5 Duplicated Revocation-Tag Constants (20 Production Definitions)

All 20 constants are replaced by `actors.status` (`ActorStatus`) in Phase 2
(the 4-tag set is `disabled`, `status:suspended`, `role:revoked`,
`rbac:denied`; the 7-tag set adds `status:disabled`, `status:revoked`,
`revoked`). Alongside these 20 named constants, Phase 2 also removes inline
`rbac:denied` literals at `core/src/state/approval.rs:70`,
`packages/diff/src/policy.rs:451`, and `imp/src/store_seed.rs:144, 439`:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Location | Constant | Count |
|---|---|---:|
| `core/src/state/approval.rs:1360` | `REVOKED_TAGS` | 7 |
| `imp/src/scope_binding.rs:499` | `REVOKED_TAGS` | 7 |
| `packages/computer/src/command_handlers.rs:92` | `REVOKED_PRINCIPAL_TAGS` | 7 |
| `state/store/src/backend.rs:213` | `REVOKED_NODE_TAGS` | 4 |
| `state/http/src/scoped_tokens/revocation.rs:34` | `REVOCATION_TAGS` | 4 |
| `agent/src/mcp_external/tools.rs:83` | `REVOKED_ACTOR_TAGS` | 4 |
| `packages/services/src/elevations.rs:929` | `REVOKED_PRINCIPAL_TAGS` | 4 |
| `packages/skills/src/command_handlers.rs:68` | `REVOKED_PRINCIPAL_TAGS` | 4 |
| `packages/computer/src/host/approval.rs:87` | `REVOKED_ACTOR_TAGS` | 4 |
| `packages/tasks/src/after_commit.rs:54` | `REVOKED_NODE_TAGS` | 4 |
| `packages/knowledge/src/tools.rs:678` | `REVOKED_NODE_TAGS` | 4 |
| `packages/flywheel/src/pure_store.rs:41` | `REVOKED_PRINCIPAL_TAGS` | 4 |
| `packages/diff/src/command_handlers.rs:209` | `REVOKED_ACTOR_TAGS` | 4 |
| `packages/cos/src/control.rs:53` | `REVOKED_NODE_TAGS` | 4 |
| `packages/swarm/src/actor_bridge/mod.rs:163` | `REVOKED_ACTOR_TAGS` | 4 |
| `packages/swarm/src/chat_digest.rs:38` | `REVOKED_OWNER_TAGS` | 4 |
| `packages/swarm/src/commit_policy.rs:50` | `REVOKED_OWNER_TAGS` | 4 |
| `packages/swarm/src/task_dispatch.rs:17438` | `RUNNER_REVOKED_TAGS` | 4 |
| `packages/swarm/src/tools/promote.rs:158` | `REVOKED_TAGS` | 4 |
| `state/http/src/scoped_tokens/revocation.rs:35` | `REVOKED_ACTOR_TAGS` (write-stamp: `role:revoked`, `offline`) | 2 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 7. Concrete Cruft Deletion Checklist

Per `subtract-before-you-add.md` and
`migrate-callers-then-delete-legacy-apis.md`, delete each item in the same
phase that migrates its callers (no lingering compatibility modes):

### 7.1 Enums & Structs

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Delete | Location | Replacement | Phase |
|---|---|---|---:|
| `PolicyTenancyMode` (both copies) | `core/src/state/policy.rs:210`, `state/store/src/policy/model.rs:211` | Single `StoreRoster` in `core::state` | 1 |
| `TenancyMode` | `packages/services/src/rbac.rs:67` | `StoreRoster` | 1 |
| `PrincipalAccess::SingleUser` | `state/store/src/rpc_server/read_policy.rs:173` | Uniform `Owner`/`Admin`/`Member`/`Delegated`/`Restricted` | 1 |
| `ProvenanceMode` | `packages/knowledge/src/memory.rs:115` | `StoreRoster` (`owners` / `members`) | 1 |
| `BridgeTenancy` | `packages/swarm/src/actor_bridge/mod.rs:167` | Direct `actors` lookup | 1 |
| `ApprovalStoreTenancy` | `packages/computer/src/host/approval.rs:91` | Direct `actors` lookup | 1 |
| `GrantorTenancy` | `packages/flywheel/src/merge_train/shell.rs:1288` | Direct `actors` lookup | 1 |
| `StoreTenancyProbe` | `packages/services/src/settings/scopes.rs:1228` | Direct `actors` lookup | 1 |
| Duplicate `OwnershipBatchCtx` | `packages/services/src/rbac/ownership_batch.rs:17` (and `multi_user_cfg` at `state/store/src/policy.rs:2035`) | Single `state/store` sponsor validator | 1 |
| `StoreMember`, `StoreMemberRole`, `StoreMemberStatus` | `packages/services/src/rbac/members.rs:40, 96, 124` | `ActorRecord`, `SovereignRole`, `ActorStatus` | 2 |
| `PrincipalRole::Agent`, `PolicyRole::Agent` | `packages/services/src/rbac.rs:145`, `core/src/state/policy.rs:63` | `ActorKind::Delegated` | 2 |
| `PrincipalKind`, `Principal::{Human, Agent}` | `state/http/src/auth.rs:113, 125` | `ActorId` + `ActorKind` | 3 |
| `DeviceScope::Owner` | `state/http/src/device_auth.rs:107` | `DeviceScope::Full` (clamped to live actor) | 3 |
| `ScopedTokenKind::{HumanAccess, ChildAgentAccess}` | `state/http/src/scoped_tokens.rs:265` | `CredentialKind::ScopedToken` + `parent_token_id` | 3 |
| `TailscaleOwnerPin` | `state/http/src/tailscale.rs:2123` | `actor_credentials` (`Tailscale`) | 2/3 |
| `AgentPermissionPolicy` (rename) | `packages/permissions/src/policy.rs:141` | `AutonomyPolicy` | 4 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 7.2 Fields, Config Keys, CLI Flags & Env Vars

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Delete | Location | Replacement | Phase |
|---|---|---|---:|
| `CommitCallerAuth.multi_user` | `core/src/state/wire.rs:856` | `is_sovereign`, `root_sponsor`, `can_approve_decisions` | 1 |
| `ReadAuthContext.multi_user` (and `is_human` in P2) | `core/src/state/helpers.rs:738-739` | `is_sovereign`, `root_sponsor` | 1/2 |
| `enforce_owner_only_in_multi_user` (dead write-only) | `core/src/state/policy.rs:289`, `state/store/src/policy/model.rs:258`, `imp/src/store_seed.rs:456` | Always enforced; stripped on migration | 1 |
| `PolicyRbacDoc.tenancy`, `RbacConfig.tenancy`, `TrustedContext.tenancy` | `core/src/state/policy.rs:275`, `state/store/src/policy/model.rs:244`, `packages/services/src/rbac.rs:190, 879` | `roster: StoreRoster` | 1 |
| `StoreServerAuth.multi_user`, `CommitStampCtx.server_multi_user`, `SubjectAuth.ctx_multi_user` | `state/store/src/rpc_server/auth.rs:74`, `state/store/src/rpc.rs:312`, `state/store/src/policy/engine.rs:1053` | None (uniform) | 1 |
| `TokenStoreCtx.server_multi_user` | `state/http/src/scoped_tokens.rs:726` | None (uniform) | 1 |
| `StoreSettingsView.multi_user` & `"multi_user"` key | `packages/services/src/settings/scopes.rs:120, 623, 1123` | `sovereign_actor_count` (derived) | 1 |
| `InboxWaitMutation.multi_user`, `ReactionAuth.multi_user`, `NodeVisibilityReq.multi_user` | `packages/swarm/src/commit_policy.rs:787`, `packages/swarm/src/reactions.rs:1769`, `packages/swarm/src/store_host.rs:626` | None (uniform) | 1 |
| `LandingReceiptValidator.single_user_owner`, `TaskUnparkValidator.single_user_owner` | `packages/flywheel/src/pure_store.rs:644`, `packages/flywheel/src/unpark_guard.rs:69` | `StoreRoster` / `CommitCallerAuth` | 1 |
| `StoreSeedArgs.multi_user` (`--multi-user`), `StoreSeedReport.multi_user`, `SeedApplyOpts.multi_user` | `imp/src/store_cli.rs:37-38`, `imp/src/store_seed.rs:71, 84` | None (`--owner` standalone) | 1 |
| `IMP_MULTI_USER` env var | `imp/src/store_server.rs:1646, 2609, 2719, 4538`, `imp/src/ui_bridge.rs:498`, `imp/src/store_seed.rs:1634` | None | 1 |
| `event.meta["multi_user"]` & `inspect.status` `"multi_user"` | `state/store/src/hooks.rs:1500`, `imp/src/host_commands.rs:715` | None / `sovereign_actor_count` | 1 |
| `[plugins.rbac.tenancy]` mode & `provenance_mode` schema | `packages/services/plugin.toml:138`, `packages/knowledge/plugin.toml:60-65` | `roster` (`owners`, `members`) | 1 |
| 6 boolean flags on `AuthenticatedIdentity` | `state/http/src/auth.rs:296, 299, 302, 306, 311, 315` | `ResolvedAuth.credential_kind` | 3 |
| Static `user_name` on `/api/mvp/plugins` | `clients/web/src/static_host.rs:202`, `imp/src/ui_bridge.rs:432-439` | `GET /api/auth/status` actor profile | 4 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 7.3 Functions, Methods & Shims

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Delete | Location | Replacement | Phase |
|---|---|---|---:|
| `is_multi_user_meta_body`, `is_multi_user_backend`, `store_meta_forces_shared` | `core/src/state/seam.rs:1300, 1309, 1445` | None | 1 |
| `is_effective_multi_user_backend`, `is_multi_user_state` | `core/src/state/approval.rs:320, 329` | None | 1 |
| `StoreBackendExt::is_multi_user` | `core/src/state/ext.rs:122` | None | 1 |
| `validate_multi_user_principal`, `validate_multi_user_commit`, `effective_fallback_caller` | `core/src/state/backend.rs:618, 638, 671` | Unconditional `validate_caller_principal` / `validate_commit_actors` | 1 |
| `Store::{is_multi_user, set_multi_user, with_multi_user}` | `state/store/src/store.rs:980, 991, 1057` | None | 1 |
| `is_store_meta_multi_user{,_conn}` | `state/store/src/memory.rs:1020`, `state/store/src/sqlite.rs:1989, 2008` | None | 1 |
| `is_multi_user_store`, `is_effective_multi_user_store`, `is_effective_multi_user_state` | `state/store/src/policy.rs:1770, 1776, 1889` | None | 1 |
| `is_default_human`, `allows_legacy_default_human_owner`, `is_multi_user_meta_with_fn` | `state/store/src/policy/engine.rs:1012, 1018, 1624` | None | 1 |
| `StoreServerAuth::{with_multi_user, is_multi_user}`, `verify_remote_*multi_user*`, `ensure_store_multi_user*`, `propagate_sibling_multi_user` | `state/store/src/rpc_server/auth.rs:341, 346, 401, 415, 420, 428, 435` | None | 1 |
| `is_multi_user_store_meta`, `set_cloud_bootstrap_multi_user`, `require_multi_user_principal`, `TokenStoreCtx::resolve_tenancy`, `is_effective_multi_user` | `state/http/src/auth.rs:2046`, `state/http/src/device_auth_handlers.rs:111`, `state/http/src/scoped_tokens.rs:686, 730`, `state/http/src/scopes.rs:1065` | Uniform `evaluate_actor_access` | 1 |
| `TenancyMode::{single_user, multi_user}`, `is_default_human_principal`, `empty_multi_user_tenancy`, `override_single_user_for_multi_user`, `backend_is_multi_user`, `resolve_state_multi_user` | `packages/services/src/rbac.rs:81, 85`, `packages/services/src/rbac/members.rs:180, 526, 532, 922, 1981` | `StoreRoster` | 1 |
| `is_effective_multi_user`, `load_store_meta_multi_user`, `resolve_multi_user_human_tier`, `multi_user_tag_role`, `is_effective_multi_user_store`, `probe_store_tenancy`, `reject_non_multi_user_human`, `authorize_multi_user_requester` | `packages/services/src/rbac/protected_roots.rs:236`, `packages/services/src/rbac/read_auth.rs:228, 446`, `packages/services/src/rbac/inbox_guard.rs:223`, `packages/services/src/services.rs:821`, `packages/services/src/settings/scopes.rs:1263, 1298`, `packages/services/src/computer_approval.rs:556` | Uniform roster/actor checks | 1 |
| `probe_multi_user_tenancy`, `is_default_human`, `is_effective_multi_user_state`, `meta_forces_multi_user`, `parse_member_role_status` | `packages/swarm/src/actor_bridge/mod.rs:172, 183`, `packages/swarm/src/commit_policy.rs:124, 141, 409` | Single `core`/`state/store` resolver | 1 |
| `is_multi_user_config_path`, `policy_rbac_multi_user`, `human_actor_nodes_indicate_multi_user`, `is_multi_user_store`, `is_multi_user_state` | `packages/swarm/src/waiting.rs:1534, 1566, 1581, 1600, 1620` | `root_sponsor` / `StoreRoster` | 1 |
| `config_is_multi_user`, `with_single_user_owner` (x2), `is_single_user_ui_principal`, `stock_single_user` (rename `stock_default`) | `packages/flywheel/src/lib.rs:595`, `packages/flywheel/src/pure_store.rs:663`, `packages/flywheel/src/unpark_guard.rs:77`, `packages/flywheel/src/source.rs:761`, `packages/flywheel/src/config.rs:1585` | Uniform `StoreRoster` | 1 |
| `config_has_multi_user_tenancy`, `read_store_tenancy`, `is_active_multi_user_owner`, `load_*_tenancy*` | `packages/tasks/src/tools.rs:2069`, `packages/computer/src/host/approval.rs:789, 798`, `packages/knowledge/src/tools.rs:452, 461, 468` | Uniform `StoreRoster` | 1 |
| `probe_store_multi_user_and_uid`, `is_config_multi_user` | `imp/src/store_server.rs:4039`, `imp/src/ui_bridge.rs:377` | `verify_pinned_store_uid` + `sovereign_count` | 1 |
| 5 `store_members_*populated*` helpers | `core/src/state/seam.rs:1365`, `state/store/src/backend.rs:150`, `state/store/src/policy/engine.rs:1620`, `packages/swarm/src/commit_policy.rs:109, 196` | Single `count_non_revoked_sovereign_actors` | 2 |
| `owned_agent_namespace_owner`, `owned_agent_controller`, `controller_of_backend`, `effective_controller_backend` | `core/src/state/seam.rs:1291`, `state/store/src/policy/engine.rs:998`, `core/src/state/approval.rs:346, 393` | `actors.{sponsor_id, root_sponsor_id}` | 2 |
| `human_caller` (stale `"human:local"` doc), `Caller::human_owner`, `Handle::human_owner` (0 callers) | `core/src/state/helpers.rs:90-93`, `core/src/state/wire.rs:388, 649` | Explicit `Caller::actor(ActorId)` | 2 |
| `is_human_principal`, `is_agent_principal`, `canonical_human_principal`, `canonical_agent_principal` | `core/src/state/wire.rs:280, 284, 292, 305` | `ActorId::parse` + `ActorKind` (retained only inside `migrate_v5` until P4) | 2/4 |
| `UiBackend::pair_{create,list,revoke,status}` & `open_offline_device_store*` | `imp/src/widgets.rs:425-450`, `imp/src/ui_bridge.rs:110-205`, `clients/web/src/tailscale.rs:1351, 1376` | Direct `impromptu_store_http::DeviceAuthStore` | 3 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 7.4 Duplicate Constants, Files & Legacy Store Keys

-   **Phase 1:** `store:meta` keys `profile`, `tenancy`, `multi_user` and tag
    `mode:multi-user` (`state/http/src/auth.rs:2055`); 6 legacy
    `state:human:owner:*` store-wide operational keys (Section 5.4, incl.
    `STATE_ROLE_POOL_STOPPED_NODE_ID` at `packages/swarm/src/role_pool.rs:66`).
-   **Phase 2:** `DEFAULT_HUMAN_ID`, `DEFAULT_HUMAN_PRINCIPAL`,
    `DEFAULT_AGENT_PRINCIPAL` (`core/src/state/wire.rs:20-22`);
    `SUPERVISE_OWNER_PRINCIPAL` (`imp/src/supervise/updater.rs:59`);
    `OWNER_HANDLE_DELIM` (`core/src/state/seam.rs:56`); 3 copies of
    `STORE_MEMBERS_TABLE` (`core/src/state/seam.rs:62`,
    `packages/services/src/rbac/members.rs:33`,
    `packages/flywheel/src/pure_store.rs:40`); duplicate `EDGE_KIND_OWNED_BY`
    (`core/src/state/approval.rs:34`, `state/store/src/policy.rs:114`); all 20
    revocation-tag constants in Section 6.5; `store_members` table.
-   **Phase 3:** `clients/web/src/device_auth.rs` (2,194 LOC) and
    `clients/web/src/device_auth_test.rs` (plus duplicate `auth_dir` /
    `instance_id` helpers in `clients/web/src/auth.rs` once unused);
    `TAILSCALE_OWNER_PIN_NODE_ID` (`state/http/src/tailscale.rs:55`);
    standalone `mcp-agents.toml` registry
    (`agent/src/mcp_external/auth.rs:28`);
    `POST /api/v1/members/{principal}/revoke`
    (`state/http/src/server.rs:750`).
-   **Phase 4:** All hardcoded `'human:owner'` fallbacks in `clients/web/`,
    `packages/*/ui/`, and `clients/mobile/` (Appendix A);
    `default_human_wait_tag*`
    (`packages/swarm/src/waiting_sync.rs:1079, 1126, 3723`);
    `EVENT_PERMISSION_AUTO_ALLOWED` legacy `"agents.*"` string
    (`packages/permissions/src/policy.rs:18`).

--------------------------------------------------------------------------------

## 8. Disjoint Executable Phased Implementation Roadmap

Each phase leaves the workspace compiling, green, and independently
revertible. Because `multi_user` spans 1,179 production lines across 117 files
(plus 1,320 inline/dedicated test lines), Phases 1 and 2 note an optional
internal `a`/`b` split seam if a single change exceeds reviewable diff size.
Any downstream external `StoreBackend` or `UiBackend` adapter outside this
repository updates alongside Phases 1--3.

### Phase 1: Collapse Single/Multi-User Tenancy (`N = 1 == N > 1`)

-   **Goal:** Delete all 6 dual-mode enums, `store:meta` tenancy flags/tags,
    `IMP_MULTI_USER`, `--multi-user`, `allows_legacy_default_human_owner`, and
    `is_*multi_user*` probes. Run every Store on uniform `StoreRoster { owners,
    members }` (temporarily still keyed by `human:<id>`/`agent:<id>` in
    `store_members` so Phase 1 stays focused and reviewable). Seed `N = 1`
    owner explicitly on local `imp up` / solo `store.db`, keep loopback
    `auto_bearer` strictly at the HTTP edge (`S = 1`), decouple `StoreProfile`
    to `S <= 1`, strip `enforce_owner_only_in_multi_user`, persist the
    one-shot marker
    `store_meta['tenancy_migration_version'] = '1'` atomically with the
    `store:meta` strip, and migrate the 6 store-wide `state:human:owner:*`
    keys (Section 5.4).
-   **Target crates/files:** `core/src/state/*` and `imp/src/*` (requires
    `IMPROMPTU_OWNER_APPROVED_CORE=1`), `state/store/src/*`,
    `state/postgres/src/*`, `state/http/src/*` (tenancy flags only),
    `packages/services/src/*`, `packages/swarm/src/*`,
    `packages/flywheel/src/*`, `packages/{tasks,knowledge,computer,diff,skills,
    cos,media}/src/*`, `packages/{services,knowledge}/plugin.toml` (note
    `packages/telemetry/Cargo.toml:37-38` and
    `tools/ci/file_failure_issue.py:374` are test-target references only).
    *(Optional split: 1a adds `StoreRoster` + migrates `core/`/`state/` +
    `StoreProfile`; 1b deletes all `packages/*` + `imp/` dual-mode callers and
    removes the old enums/flags.)*
-   **Fence / Non-Goals:** Zero `actor:<id>` ID rename, zero `Credential`
    refactor, zero UI/CSS edits (except updating the 6 `state:human:owner:*`
    node IDs in `packages/flywheel/ui/` and `packages/swarm/ui/` in lockstep,
    or deferring UI reads until Phase 4 with a clean cutover in 1b).
-   **Must-Handle Edge Cases:**
    1.  `N = 1` local `store.db` keeps `StoreProfile::Personal` and
        `resolve_client_only == false` (cron/automations stay enabled).
    2.  Empty-roster previously-shared `store.db` records
        `store_meta['tenancy_migration_version'] = '1'` and stays `S = 0`
        across repeated Phase 1 boots and Phase 2's `migrate_v5` (never
        auto-seeds `human:owner` or `actor:owner`).
    3.  Populated `store_members` store never auto-seeds `human:owner`, while
        an existing solo store seeds `human:owner` as an ordinary explicit
        `Owner` row (and rejects omitted/`OMITTED_ACTOR`/bare `"human"`).
    4.  Existing `policy:rbac` with `enforce_owner_only_in_multi_user` and
        `tenancy.mode` loads cleanly under `#[serde(deny_unknown_fields)]`.
    5.  Paused `state:human:owner:swarm.task_dispatch.pause` and stopped
        `swarm.pool.stopped` latches merge with fail-safe OR/union.
-   **Security Invariants:** Any `human:stranger` on an `N = 1` store is
    denied `Owner` (`state/store/src/policy/engine.rs:1106, 1357` closed);
    revocation and `device_scope` clamping run for all `N`
    (`state/http/src/auth.rs:2154` closed);
    `auto_bearer` disables automatically when `S > 1` or on any
    non-loopback/forwarded request; `imp/src/wiring.rs` and
    `imp/src/store_server.rs` propagate config/Store errors instead of falling
    back silently.
-   **Deterministic Test Oracles:**
    `cargo test -p impromptu_core -p impromptu_store -p impromptu_store_http
    -p impromptu_services -p impromptu_swarm -p impromptu_flywheel -p
    impromptu` (incl. `multi_user_auth_test`, `multi_user_security_soak_test`,
    `declarative_policy_test`, `rbac_elevations_test`, `inbox_policy_test`,
    `architecture_test`); `rg` assertion of `0` production hits for
    `PolicyTenancyMode`, `TenancyMode`, `IMP_MULTI_USER`,
    `allows_legacy_default_human_owner`, `is_effective_multi_user_state`, and
    `enforce_owner_only_in_multi_user`; `./tools/verify/doctor.sh --strict`.

### Phase 2: Canonical `Actor` Schema, `migrate_v5` & Sponsor Attenuation

-   **Goal:** Introduce `ActorId` (`actor:<id>`), `ActorKind::{Sovereign,
    Delegated}`, `SovereignRole::{Owner, Member}`, `ActorStatus::{Active,
    Disabled, Revoked}`, `ActorCeiling`, the `actors` and `actor_credentials`
    ORM tables (replacing
    `store_members` and preserving `external_iss`/`external_sub` plus
    `store:tailscale_owner_pin` atomically), `actor:<id>` graph nodes +
    `sponsored_by` edges, live
    bounded sponsor-chain attenuation (`MAX_DELEGATION_DEPTH = 8`), and
    idempotent `migrate_v5_unified_actors` (SQLite + PostgreSQL). Delete all 20
    duplicated revocation-tag constants, `owned_agent_namespace_owner` /
    `OWNER_HANDLE_DELIM`, `DEFAULT_HUMAN_PRINCIPAL`, `human_caller`,
    `Caller::human_owner`, `Handle::human_owner`, and the 5
    `store_members_*populated*` helpers.
-   **Target crates/files:** `core/src/state/{wire,seam,policy,approval,
    helpers,backend}.rs` (`IMPROMPTU_OWNER_APPROVED_CORE=1`, net-neutral/
    negative LOC), `state/store/src/{sqlite,memory,policy,policy/*,backend}.rs`,
    `state/postgres/src/{schema,backend,rpc_stdio,migrate}.rs`,
    `packages/services/src/{rbac,rbac/*,elevations,decision,inbox}.rs`,
    `packages/services/src/settings/*.rs`,
    `packages/swarm/src/{actors,edges,commit_policy,waiting*}.rs`,
    `packages/swarm/src/actor_bridge/*.rs`,
    revocation-tag sites in Section 6.5, the 4 `DEFAULT_HUMAN_PRINCIPAL`
    lines in `agent/src/{mcp_bridge,mcp_tools_lead,standing}.rs` (plus
    `state/http/src/` `store_members` table-name/OIDC/Tailscale reads, and
    `actors`/`actor_credentials` additions to the protected-table lists in
    `clients/web/src/frame.rs:2455, 2747` and
    `clients/web/components/frame_commit.ts:51, 55` so Phase 2 stays
    compile-clean and `<imp-frame>`-safe).
    *(Optional split: 2a `actors` table + `migrate_v5` + attenuation in
    `core/`/`state/`; 2b `packages/*` caller migration + deletion of
    `store_members` and revocation-tag duplicates.)*
-   **Fence / Non-Goals:** Zero `auth_dir` file-format changes (Phase 3 reads
    `legacy_principal` only until Phase 3 rewrites sidecars), zero new CLI
    subcommands, zero `packages/permissions/` schema edits, zero UI redesign.
-   **Must-Handle Edge Cases:**
    1.  Collision where both `human:alice` and `agent:alice` exist maps
        deterministically to `actor:alice` and `actor:agent-alice` with zero
        lost edges/events/tags.
    2.  Multi-hop `Sovereign -> Delegated (d=1) -> Delegated (d=2) -> ... ->
        d=8` attenuates live; `d=9` and sponsor cycles are rejected; revoking
        or narrowing an intermediate hop immediately blocks all descendants.
    3.  Migrated `guest` stays `ReadOnly` + `UntrustedData` +
        `can_delegate = false` + `can_approve_decisions = false`; migrated
        `admin` keeps `CommitPrivilege::Admin` and `Request` provenance.
    4.  Deleted `human:*` and `agent:*` tombstones both migrate to `Revoked`
        (symmetric); `Revoked > Disabled > Active` precedence holds; `Revoked`
        cannot transition back to `Active`.
    5.  Read-only open of an unmigrated `store.db` fails closed; re-running
        `migrate_v5_unified_actors` is an `O(1)` idempotent no-op; atomic
        last-`Owner` guard rejects concurrent demotion/revocation of the final
        active `Owner`.
-   **Security Invariants:** All 6 hard `Delegated` prohibitions (Section 4.3)
    hold structurally; `actors` is the sole authority/revocation source (never
    `actor:<id>` node tags or ID prefixes); zero LLM/agent-loop types in
    `core/` or `state/store/`.
-   **Deterministic Test Oracles:** New `migrate_v5` fixture tests covering
    all 4 Section 5.1 states, `human:x`/`agent:x` collision, `store.db`
    idempotency, read-only refusal, and `store.db.pre-v5.bak`; multi-hop
    attenuation & privilege-escalation regression tests in `impromptu_store`
    and `impromptu_services`; PostgreSQL migration test in
    `impromptu_postgres_store`; `rg` assertion of `0` hits for `rbac:denied`
    and `STORE_MEMBERS_TABLE` outside `migrate_v5`;
    `./tools/verify/doctor.sh --strict`.

### Phase 3: Unified `Credential`s, `Invite`s, `auth_dir` & `imp actor` CLI

-   **Goal:** Wire `actor_credentials` (created in Phase 2) across all 7
    implemented `CredentialKind`s and unify `AuthBackend` onto `ResolvedAuth`
    (`(actor_id, credential_id, scopes)`), drop `AuthenticatedIdentity`'s 6
    boolean flags, `Principal::{Human, Agent}`, `DeviceScope::Owner`,
    `ScopedTokenKind`, and `TailscaleOwnerPin` / `TAILSCALE_OWNER_PIN_NODE_ID`
    (reads already
    backed by `actor_credentials`). Upgrade `devices.db`,
    `scoped_tokens.db`, `invites.db`, `run/store_auth.toml`, and import
    `mcp-agents.toml` with zero digest changes. Delete duplicate
    `clients/web/src/device_auth.rs` (2,194 LOC) + `UiBackend::pair_*`. Add
    `/api/v1/actors*`, `imp actor {list,get,create,invite,disable,enable,
    revoke,transfer,cred}`, `imp pair --actor <id>`, and `S = 1 -> S = 2`
    browser cookie continuity on invite creation.
-   **Target crates/files:** `state/http/src/{auth,device_auth,
    device_auth_handlers,scoped_tokens,scoped_tokens/revocation,invites,oidc,
    tailscale,auth_exchange,scopes,server,sse}.rs`,
    `clients/web/src/{device_auth.rs,device_auth_test.rs,auth.rs,tailscale.rs,
    lib.rs}`, `agent/src/mcp_external/{auth,tools}.rs`,
    `imp/src/{cli/mod.rs,cli/actor.rs,cli/pair.rs,cli/lifecycle.rs,
    supervise.rs,store_server.rs,ui_bridge.rs,widgets.rs}`
    (`IMPROMPTU_OWNER_APPROVED_CORE=1`).
-   **Fence / Non-Goals:** Do NOT implement `Ed25519Key` or `Passkey`
    (reserved, zero new 3P crates); zero `packages/permissions/` edits; zero
    frontend `.ts`/`.css` redesign.
-   **Must-Handle Edge Cases:**
    1.  Existing paired iOS/browser device refresh and access tokens in
        `devices.db` continue authenticating after v1 -> v2 upgrade with zero
        re-pairing; unmapped `human:owner` device against a previously shared
        Store is revoked and returns `403`.
    2.  One `Sovereign` actor holds multiple simultaneous credentials (e.g.
        `Oidc` + `Tailscale` + 2 `PairedDevice`s); revoking one leaves the
        others active, while revoking the actor terminates all of them and
        closes live SSE streams.
    3.  Duplicate `(kind, issuer, subject)` binding across two actors is
        rejected atomically; `external_iss`/`external_sub` remain immutable.
    4.  Concurrent redemption of a `max_uses = 1` `impi1.` invite has exactly
        one winner; Store CAS failure rolls back invite consumption.
    5.  `imp actor invite` on `S = 1` mints/keeps the owner's `PairedDevice`
        cookie so `S = 1 -> S = 2` disables `auto_bearer` without locking out
        the owner; `imp pair` without `--actor` fails closed when `S > 1`.
-   **Security Invariants:** Zero token digests, refresh hashes, session
    cookies, or HMAC secrets ever appear in `actor_credentials` or
    `store/export`; `Delegated` actors cannot mint/redeem invites or mint
    non-attenuated credentials; `0` secrets accepted in CLI `argv`;
    `clients/web` adds zero new crate dependencies.
-   **Deterministic Test Oracles:** `cargo test -p impromptu_store_http -p
    impromptu_ui -p impromptu_agents -p impromptu` (incl. `cloud_pairing_test`,
    `sse_ring_test`, `store_http_cli_test`, new `devices.db`/`scoped_tokens.db`/
    `invites.db`/`mcp-agents.toml` upgrade tests, `store/export` zero-secret
    assertion, and `imp actor` CLI round-trip tests);
    `./tools/verify/doctor.sh --strict` (verifying `dep-budget` unchanged).

### Phase 4: Permissions Binding, `agent/` Routing, Unified UI & Final Cleanup

-   **Goal:** Bind `packages/permissions/` `(What, Where, When)` to `ActorId`
    and `Scope` (`PermissionRulesDoc` v2, `policy:actor:<id>:permissions`,
    `policy:scope:<id>:permissions`, deny-wins + sponsor cap,
    `AutonomyPolicy`). Route `agent/` `decision:v1` cards and default replies
    strictly through `root_sponsor` (removing `is_human_principal` checks in
    `agent/src/inbox_broker.rs` and verifying `root_sponsor` routing across
    `agent/src/{mcp_tools_lead,standing}.rs`). Update `clients/web/`,
    `packages/*/ui/`, and `clients/mobile/`: replace all hardcoded
    `'human:owner'` fallbacks and `store_members` references, derive
    multi-user chrome strictly from `sovereign_actors.len() > 1`, unify
    `packages/workbench/ui/spaces_settings.ts` into the `All · People · Agents`
    Actors directory with invite flow and 1-tap credential/actor revoke,
    re-key offline outbox queues, delete remaining `human:`/`agent:` prefix
    shims (plus `/api/auth/devices*` alias), sync `specs/multi-user.md`,
    `specs/scoped-state.md`, `ARCHITECTURE.md`, and add a permanent
    `tools/verify/doctor.sh` ratchet forbidding reintroduced `multi_user` /
    `PolicyTenancyMode` / `REVOKED_*_TAGS` / `'human:owner'` fallbacks.
-   **Target crates/files:** `packages/permissions/src/*`,
    `agent/src/{inbox_broker,inbox_decision,mcp_bridge,mcp_tools_lead,
    standing,permission_policy}.rs`, `clients/web/{components,shell,src}/*`,
    `packages/{workbench,swarm,flywheel,tasks,views}/ui/*`,
    `clients/mobile/{src,ios,rust}/*`, `core/src/state/wire.rs` (final shim
    removal, `IMPROMPTU_OWNER_APPROVED_CORE=1`), `tools/verify/doctor.sh`,
    `specs/{multi-user,scoped-state}.md`, `ARCHITECTURE.md`, and the 6
    non-spec Markdown files in Section 6.3.
-   **Fence / Non-Goals:** Keep `agent/` strictly as a package; keep
    `packages/permissions/` L1-pure and `Store`-free; coordinate cleanly after
    any in-flight `packages/permissions/ui/` extraction.
-   **Must-Handle Edge Cases:**
    1.  A non-`Owner` `Member` cannot grant their `Delegated` agent
        `ActionMatcher::Any` or `OneWay` past the `Member`'s own rules, and a
        `Deny` at Store, Scope, or ancestor level always overrides a child
        `Allow`.
    2.  Alice's `Delegated` agent opens a `decision:v1` card: it routes to
        Alice, is invisible in Bob's private scope, and Bob (peer `Member`)
        and Alice's agent are both rejected when attempting to approve it.
    3.  Existing `v1` `policy:tool_access.rules` documents evaluate unchanged
        without manual edits.
    4.  `S = 1` UI hides multi-user chrome (no login wall, no redundant member
        badges); adding a second `Sovereign` actor reveals it live via SSE
        without reload.
    5.  Pending offline outbox mutations stored under the legacy `human:owner`
        cache hash replay/re-key cleanly under `actor_id` with zero lost
        drafts.
-   **Security Invariants:** `Delegated` actors never write
    `policy:actor:*:permissions` or approve `decision:v1`; UI never assumes
    `'human:owner'` when unauthenticated (fails closed to sign-in/pairing);
    one-way actor revocation is gated behind `<imp-confirm-gate>`.
-   **Deterministic Test Oracles:** `cargo test -p impromptu_permissions -p
    impromptu_agents`; `./clients/web/scripts/build_frontend.sh`;
    `clients/web/tests/invariants.test.ts` and
    `clients/web/tests/interaction_roundtrip.ts` (desktop `1440x900` and
    mobile `375x812`, `S = 1` and `S = 2` parity); `clients/mobile` Swift/Rust
    unit tests; `./tools/verify/doctor.sh --strict` (including the new
    anti-regression ratchet); `./tools/verify/pre_push_audit.sh --skip-tests`.

--------------------------------------------------------------------------------

## 9. Consequences, Risks & Deferred Follow-Ups

-   **Positive:** Eliminates an entire class of "works in single-user, `403`s
    in multi-user" bugs, deletes 6 dual-mode enums, 5 `store:meta` encodings,
    20+ tenancy probes, 20 divergent revocation-tag lists, and ~2,200 LOC of
    duplicate `clients/web/src/device_auth.rs`, enables zero-cliff `N = 1 ->
    N > 1` invites, and makes multi-user agents and sub-agents safe by
    construction while keeping `agent/` a package.
-   **Costs & risks:**
    -   *Test-suite churn:* 1,320 `multi_user` and 3,122 `human:owner` lines
        sit in inline/dedicated tests (plus 16k `human:` / 13k `agent:` total
        matches). Tests protecting only deleted dual-mode branches are removed;
        remaining fixtures migrate to explicit `actor:<id>` helpers.
    -   *Auth-path read cost:* Live sponsor-chain checks perform up to
        `MAX_DELEGATION_DEPTH + 1 = 9` `O(1)` `TableGet`s (typically 1 for
        `Sovereign`, 2 for direct `Delegated`), offset by deleting the
        `store:meta` probe, the `store_members` `limit(1)` probe, the
        actor-node revocation read, and the two-pass `CommitValidator` retry.
    -   *One-way schema upgrade:* Older binaries cannot read a `v5` Store;
        mitigated by `min_reader_schema_version` and `0600` `*.pre-v5.bak` /
        `*.pre-v2.bak` backups created before migration.
    -   *Shared-host `S = 1 -> S = 2` transition:* Disabling `auto_bearer` at
        `S > 1` is strictly safer on shared hosts; CLI-only `imp actor invite`
        users without an active browser cookie pair once via `imp pair
        --actor <id>` (printed as a hint when `S` transitions from `1` to `2`).
-   **Deferred follow-ups (outside Phases 1--4):**
    -   `CredentialKind::Ed25519Key` (or `p256` ECDSA reusing
        `Cargo.toml:106`) for asymmetric agent/device authentication.
    -   `CredentialKind::Passkey` (WebAuthn) for browser/mobile hardware-bound
        human authentication.
    -   Cross-Store federated `Actor` identity (each Store remains its own
        independent `actors` trust root, matching `specs/multi-user.md`).

--------------------------------------------------------------------------------

## Appendix A: Exhaustive Verified `file:line` Index

Generated directly from repository `HEAD` (2027-01-01) over OSS-exported files
(excluding `specs/` and generated `dist/`/`target/`/`www/`/`bundle/`). For
`PolicyTenancyMode`, `is_effective_multi_user_state`,
`allows_legacy_default_human_owner`, `ctx.auth.multi_user`, and
`auth.multi_user`, **every** occurrence (production and test) is listed. For
the larger symbols, **every** production occurrence (outside test files and
inline `#[cfg(test)] mod` blocks) is listed; aggregate inline/test counts are
in Section 6.1.

### A.1 `PolicyTenancyMode` -- all occurrences (33 lines, 13 files)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Hits | Lines |
|---|---:|---|
| `core/src/state/approval.rs` | 4 | 10, 1499, 1517, 1654 |
| `core/src/state/mod.rs` | 1 | 104 |
| `core/src/state/policy.rs` | 3 | 210, 275, 874 |
| `imp/tests/cos_loop_e2e_test.rs` | 2 | 37, 155 |
| `packages/cos/tests/catalog_test.rs` | 2 | 14, 81 |
| `packages/cos/tests/cockpit_and_reactions_test.rs` | 2 | 38, 161 |
| `packages/cos/tests/ingress_test.rs` | 2 | 22, 86 |
| `packages/cos/tests/loop_engine_test.rs` | 3 | 34, 164, 169 |
| `packages/cos/tests/package_contract_test.rs` | 2 | 13, 330 |
| `state/store/src/lib.rs` | 1 | 170 |
| `state/store/src/policy.rs` | 1 | 39 |
| `state/store/src/policy/engine.rs` | 6 | 11, 1345, 1353, 1367, 1872, 1876 |
| `state/store/src/policy/model.rs` | 4 | 211, 244, 959, 964 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.2 `is_effective_multi_user_state` -- all occurrences (18 lines, 7 files)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Hits | Lines |
|---|---:|---|
| `packages/swarm/src/brief_policy.rs` | 1 | 302 |
| `packages/swarm/src/commit_policy.rs` | 7 | 124, 322, 427, 612, 675, 724, 1221 |
| `packages/swarm/src/review_gate.rs` | 1 | 439 |
| `packages/swarm/src/store_rules.rs` | 2 | 5, 313 |
| `state/store/src/policy.rs` | 2 | 623, 1889 |
| `state/store/src/policy/engine.rs` | 4 | 322, 1026, 1172, 1450 |
| `state/store/src/policy/lease.rs` | 1 | 722 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.3 `allows_legacy_default_human_owner` -- all (4 lines, 2 files)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Hits | Lines |
|---|---:|---|
| `state/store/src/policy/engine.rs` | 3 | 1018, 1100, 1177 |
| `state/store/src/policy/lease.rs` | 1 | 720 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.4 `ctx.auth.multi_user` -- all occurrences (23 lines, 14 files)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Hits | Lines |
|---|---:|---|
| `core/src/state/seam.rs` | 2 | 1259, 1261 |
| `packages/diff/src/policy.rs` | 1 | 659 |
| `packages/flywheel/src/pure_store.rs` | 2 | 429, 600 |
| `packages/flywheel/tests/pure_store_test.rs` | 1 | 1198 |
| `packages/services/src/rbac/commit_checks.rs` | 2 | 491, 503 |
| `packages/services/src/rbac/inbox_guard.rs` | 2 | 698, 700 |
| `packages/services/tests/inbox_policy_test.rs` | 1 | 2105 |
| `packages/swarm/src/brief_policy.rs` | 1 | 299 |
| `packages/swarm/src/commit_policy.rs` | 4 | 587, 724, 1208, 1221 |
| `state/store/src/policy/engine.rs` | 2 | 320, 1117 |
| `state/store/src/policy/lease.rs` | 1 | 682 |
| `state/store/tests/declarative_policy_test.rs` | 2 | 9118, 9158 |
| `state/store/tests/store_proto_test.rs` | 1 | 2465 |
| `state/store/tests/store_test.rs` | 1 | 6160 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.5 `auth.multi_user` -- all occurrences (42 lines, 25 files)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Hits | Lines |
|---|---:|---|
| `core/src/state/seam.rs` | 2 | 1259, 1261 |
| `packages/computer/src/host/approval.rs` | 1 | 812 |
| `packages/computer/tests/store_fixtures.rs` | 1 | 133 |
| `packages/diff/src/command_handlers.rs` | 1 | 247 |
| `packages/diff/src/policy.rs` | 1 | 659 |
| `packages/flywheel/src/command_handlers.rs` | 1 | 179 |
| `packages/flywheel/src/merge_train/shell.rs` | 1 | 1326 |
| `packages/flywheel/src/pure_store.rs` | 2 | 429, 600 |
| `packages/flywheel/tests/pure_store_test.rs` | 1 | 1198 |
| `packages/knowledge/src/tools.rs` | 1 | 1365 |
| `packages/services/src/command_handlers.rs` | 1 | 549 |
| `packages/services/src/inbox.rs` | 2 | 1176, 1387 |
| `packages/services/src/rbac/commit_checks.rs` | 2 | 491, 503 |
| `packages/services/src/rbac/inbox_guard.rs` | 2 | 698, 700 |
| `packages/services/tests/inbox_policy_test.rs` | 2 | 2105, 5536 |
| `packages/services/tests/rbac_elevations_test.rs` | 4 | 7464, 10917, 11788, 11897 |
| `packages/skills/src/command_handlers.rs` | 1 | 157 |
| `packages/swarm/src/brief_policy.rs` | 1 | 299 |
| `packages/swarm/src/commit_policy.rs` | 4 | 587, 724, 1208, 1221 |
| `packages/tasks/src/after_commit.rs` | 2 | 1164, 1173 |
| `state/store/src/policy/engine.rs` | 2 | 320, 1117 |
| `state/store/src/policy/lease.rs` | 1 | 682 |
| `state/store/tests/declarative_policy_test.rs` | 3 | 4787, 9118, 9158 |
| `state/store/tests/store_proto_test.rs` | 1 | 2465 |
| `state/store/tests/store_test.rs` | 2 | 6160, 8426 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.6 `single_user` -- production (52 lines, 19 files)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Hits | Lines |
|---|---:|---|
| `core/src/state/seam.rs` | 2 | 1460, 1461 |
| `imp/src/ui_bridge.rs` | 1 | 409 |
| `imp/src/wiring.rs` | 1 | 304 |
| `imp/src/wiring/store_swarm.rs` | 1 | 994 |
| `packages/flywheel/src/cli.rs` | 1 | 1279 |
| `packages/flywheel/src/config.rs` | 1 | 1585 |
| `packages/flywheel/src/pure_store.rs` | 14 | 383, 389, 484, 577, 589, 644, 652, 659, 663, 664, 690, 709, 753, 803 |
| `packages/flywheel/src/source.rs` | 3 | 761, 891, 900 |
| `packages/flywheel/src/unpark_guard.rs` | 6 | 69, 77, 78, 99, 110, 263 |
| `packages/knowledge/plugin.toml` | 1 | 62 |
| `packages/knowledge/src/memory.rs` | 2 | 123, 739 |
| `packages/knowledge/src/tools.rs` | 5 | 343, 402, 515, 518, 559 |
| `packages/services/plugin.toml` | 1 | 138 |
| `packages/services/src/rbac.rs` | 4 | 1, 81, 1105, 1930 |
| `packages/services/src/rbac/members.rs` | 4 | 532, 678, 683, 996 |
| `packages/services/src/settings/scopes.rs` | 1 | 1535 |
| `packages/swarm/src/waiting.rs` | 2 | 1574, 1599 |
| `state/store/src/policy/model.rs` | 1 | 961 |
| `state/store/src/store.rs` | 1 | 1013 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.7 `SingleUser` -- production (56 lines, 28 files)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Hits | Lines |
|---|---:|---|
| `clients/web/src/static_host.rs` | 1 | 202 |
| `core/src/state/approval.rs` | 1 | 1517 |
| `core/src/state/policy.rs` | 1 | 211 |
| `imp/src/wiring.rs` | 1 | 306 |
| `imp/src/wiring/store_swarm.rs` | 1 | 996 |
| `packages/computer/src/host/approval.rs` | 1 | 215 |
| `packages/flywheel/src/lib.rs` | 1 | 1007 |
| `packages/flywheel/src/pure_store.rs` | 1 | 383 |
| `packages/flywheel/src/unpark_guard.rs` | 1 | 64 |
| `packages/knowledge/src/memory.rs` | 3 | 116, 123, 748 |
| `packages/knowledge/src/tools.rs` | 2 | 400, 528 |
| `packages/services/src/elevations.rs` | 1 | 1021 |
| `packages/services/src/rbac.rs` | 5 | 70, 82, 110, 200, 222 |
| `packages/services/src/rbac/commit_checks.rs` | 1 | 487 |
| `packages/services/src/rbac/inbox_guard.rs` | 1 | 368 |
| `packages/services/src/rbac/members.rs` | 5 | 530, 536, 544, 688, 864 |
| `packages/services/src/rbac/read_auth.rs` | 1 | 541 |
| `packages/services/src/services.rs` | 2 | 843, 1881 |
| `packages/services/src/settings/scopes.rs` | 3 | 1157, 1472, 1516 |
| `packages/swarm/src/actor_bridge/mod.rs` | 4 | 168, 179, 283, 1350 |
| `packages/swarm/src/read_markers.rs` | 1 | 432 |
| `packages/swarm/src/task_dispatch.rs` | 1 | 3915 |
| `packages/swarm/src/waiting.rs` | 3 | 1635, 1701, 4348 |
| `state/store/src/plugin_bridge.rs` | 1 | 806 |
| `state/store/src/policy.rs` | 1 | 210 |
| `state/store/src/policy/engine.rs` | 2 | 1353, 1872 |
| `state/store/src/policy/model.rs` | 2 | 212, 959 |
| `state/store/src/rpc_server/read_policy.rs` | 8 | 173, 877, 891, 1347, 1366, 1532, 1872, 1938 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.8 `TenancyMode` -- production (169 lines, 19 files)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Hits | Lines |
|---|---:|---|
| `imp/src/store_server.rs` | 3 | 2649, 2726, 4542 |
| `imp/src/wiring.rs` | 4 | 35, 304, 306, 307 |
| `imp/src/wiring/store_swarm.rs` | 3 | 994, 996, 997 |
| `packages/services/src/decision.rs` | 5 | 30, 2772, 2836, 3208, 3261 |
| `packages/services/src/elevations.rs` | 25 | 13, 157, 173, 184, 188, 196, 207, 209, 225, 787, 867, 1016, 1021, 1022, 1070, 2026, 2030, 2121, 2242, 2256, 2267, 2307, 2329, 2363, 2406 |
| `packages/services/src/inbox.rs` | 6 | 14, 1011, 1066, 1076, 2341, 2345 |
| `packages/services/src/lib.rs` | 1 | 82 |
| `packages/services/src/rbac.rs` | 16 | 67, 80, 190, 209, 222, 225, 271, 329, 343, 879, 948, 1163, 1192, 1863, 1884, 1934 |
| `packages/services/src/rbac/commit_checks.rs` | 10 | 41, 404, 467, 487, 1883, 1903, 1912, 1916, 1945, 2159 |
| `packages/services/src/rbac/inbox_guard.rs` | 23 | 42, 340, 348, 368, 440, 462, 629, 650, 668, 701, 733, 741, 810, 1023, 1542, 1552, 1662, 1795, 1809, 2198, 2412, 2482, 2640 |
| `packages/services/src/rbac/members.rs` | 30 | 2, 9, 504, 523, 526, 527, 530, 533, 535, 536, 543, 547, 548, 675, 683, 688, 693, 753, 764, 866, 888, 891, 932, 977, 986, 1395, 1407, 1826, 1982, 1985 |
| `packages/services/src/rbac/protected_roots.rs` | 7 | 40, 225, 239, 580, 891, 973, 983 |
| `packages/services/src/rbac/read_auth.rs` | 8 | 38, 48, 158, 450, 466, 485, 520, 541 |
| `packages/services/src/services.rs` | 2 | 1887, 1888 |
| `packages/services/src/settings/scopes.rs` | 11 | 24, 1154, 1361, 1381, 1469, 1472, 1473, 1484, 1516, 1518, 1535 |
| `packages/services/src/tool_access.rs` | 1 | 995 |
| `packages/services/src/tool_access_aod.rs` | 11 | 15, 1179, 1208, 1223, 1246, 1252, 1267, 1285, 1305, 1339, 1440 |
| `packages/swarm/src/waiting.rs` | 2 | 1470, 1475 |
| `packages/tasks/src/query.rs` | 1 | 921 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.9 `MultiUser` -- production (158 lines, 48 files)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Hits | Lines |
|---|---:|---|
| `clients/web/src/static_host.rs` | 1 | 202 |
| `core/src/state/approval.rs` | 5 | 318, 328, 1164, 1499, 1654 |
| `core/src/state/policy.rs` | 1 | 214 |
| `core/src/state/seam.rs` | 2 | 1299, 1307 |
| `imp/src/store_server.rs` | 3 | 2649, 2726, 4542 |
| `imp/src/wiring.rs` | 1 | 307 |
| `imp/src/wiring/store_swarm.rs` | 1 | 997 |
| `packages/computer/src/host/approval.rs` | 1 | 216 |
| `packages/flywheel/src/config.rs` | 1 | 845 |
| `packages/flywheel/src/lib.rs` | 1 | 1009 |
| `packages/flywheel/src/pure_store.rs` | 1 | 382 |
| `packages/flywheel/src/source.rs` | 1 | 905 |
| `packages/flywheel/src/unpark_guard.rs` | 1 | 64 |
| `packages/knowledge/src/lib.rs` | 1 | 1113 |
| `packages/knowledge/src/memory.rs` | 3 | 117, 124, 759 |
| `packages/knowledge/src/tools.rs` | 2 | 556, 1375 |
| `packages/services/src/computer_approval.rs` | 1 | 609 |
| `packages/services/src/elevations.rs` | 11 | 196, 209, 223, 225, 581, 1022, 1383, 2030, 2256, 2329, 2406 |
| `packages/services/src/inbox.rs` | 2 | 1076, 1383 |
| `packages/services/src/rbac.rs` | 15 | 73, 90, 111, 123, 125, 202, 225, 324, 329, 343, 482, 1035, 1163, 1192, 1934 |
| `packages/services/src/rbac/commit_checks.rs` | 6 | 2, 196, 254, 467, 1903, 1916 |
| `packages/services/src/rbac/inbox_guard.rs` | 7 | 348, 462, 650, 701, 733, 741, 1809 |
| `packages/services/src/rbac/members.rs` | 15 | 523, 527, 530, 531, 675, 693, 753, 764, 866, 891, 986, 1407, 1817, 1826, 1985 |
| `packages/services/src/rbac/protected_roots.rs` | 3 | 239, 580, 983 |
| `packages/services/src/rbac/read_auth.rs` | 4 | 159, 466, 485, 520 |
| `packages/services/src/services.rs` | 4 | 819, 842, 843, 1888 |
| `packages/services/src/settings/scopes.rs` | 10 | 11, 726, 727, 1153, 1154, 1361, 1381, 1473, 1484, 1518 |
| `packages/services/src/tool_access.rs` | 1 | 995 |
| `packages/services/src/tool_access_aod.rs` | 8 | 1174, 1208, 1223, 1267, 1285, 1305, 1339, 1431 |
| `packages/swarm/src/actor_bridge/mod.rs` | 5 | 169, 174, 177, 285, 1356 |
| `packages/swarm/src/commit_policy.rs` | 6 | 122, 406, 706, 757, 797, 975 |
| `packages/swarm/src/conversation.rs` | 1 | 1214 |
| `packages/swarm/src/reactions.rs` | 1 | 2062 |
| `packages/swarm/src/task_dispatch.rs` | 1 | 3915 |
| `packages/swarm/src/waiting.rs` | 4 | 1470, 1475, 1635, 4348 |
| `packages/tasks/src/query.rs` | 1 | 921 |
| `state/http/src/audit_export.rs` | 2 | 851, 863 |
| `state/http/src/auth.rs` | 5 | 293, 2136, 2138, 2160, 2196 |
| `state/http/src/device_auth_handlers.rs` | 2 | 281, 916 |
| `state/http/src/scoped_tokens.rs` | 2 | 684, 720 |
| `state/http/src/scoped_tokens/revocation.rs` | 1 | 87 |
| `state/store/src/backend.rs` | 1 | 160 |
| `state/store/src/plugin_bridge.rs` | 1 | 804 |
| `state/store/src/policy.rs` | 3 | 211, 1769, 1774 |
| `state/store/src/policy/engine.rs` | 2 | 1367, 1876 |
| `state/store/src/policy/model.rs` | 2 | 215, 964 |
| `state/store/src/rpc_server/auth.rs` | 2 | 433, 719 |
| `state/store/src/rpc_server/read_policy.rs` | 3 | 1855, 1967, 1977 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.10 `multi_user` -- production (1,179 lines, 117 files)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Hits | Lines |
|---|---:|---|
| `core/src/state/approval.rs` | 8 | 14, 320, 324, 329, 333, 1169, 1171, 1847 |
| `core/src/state/backend.rs` | 5 | 618, 638, 641, 652, 664 |
| `core/src/state/ext.rs` | 6 | 10, 122, 126, 700, 713, 715 |
| `core/src/state/helpers.rs` | 1 | 739 |
| `core/src/state/mod.rs` | 4 | 22, 43, 115, 116 |
| `core/src/state/policy.rs` | 2 | 289, 325 |
| `core/src/state/seam.rs` | 16 | 58, 1256, 1257, 1259, 1261, 1300, 1302, 1303, 1304, 1309, 1312, 1420, 1431, 1438, 1449, 1455 |
| `core/src/state/wire.rs` | 1 | 856 |
| `imp/src/builtins.rs` | 11 | 1099, 1220, 1222, 1224, 1388, 1409, 1417, 1425, 1769, 1772, 1773 |
| `imp/src/cli/scope.rs` | 4 | 18, 19, 378, 380 |
| `imp/src/host_commands.rs` | 7 | 322, 323, 324, 331, 646, 702, 715 |
| `imp/src/scope_binding.rs` | 4 | 9, 11, 535, 537 |
| `imp/src/store_cli.rs` | 7 | 36, 38, 68, 114, 153, 227, 228 |
| `imp/src/store_seed.rs` | 11 | 71, 84, 456, 1597, 1602, 1623, 1630, 1631, 1634, 1638, 1731 |
| `imp/src/store_server.rs` | 32 | 21, 1092, 1093, 1102, 1104, 1105, 1106, 1107, 1646, 1651, 1658, 1659, 2609, 2615, 2623, 2647, 2651, 2719, 2721, 2724, 2728, 4039, 4048, 4049, 4232, 4330, 4387, 4393, 4394, 4538, 4540, 4544 |
| `imp/src/supervise.rs` | 1 | 778 |
| `imp/src/swarm_store_host.rs` | 22 | 11, 12, 371, 372, 376, 385, 428, 433, 442, 528, 585, 597, 615, 630, 637, 780, 1210, 1215, 1227, 1232, 1244, 1272 |
| `imp/src/ui_bridge.rs` | 5 | 377, 379, 381, 415, 432 |
| `packages/computer/src/command_handlers.rs` | 4 | 18, 213, 219, 1987 |
| `packages/computer/src/host/approval.rs` | 18 | 19, 92, 791, 793, 798, 812, 827, 830, 851, 855, 857, 864, 877, 893, 935, 947, 1033, 1090 |
| `packages/cos/src/control.rs` | 3 | 29, 1864, 1866 |
| `packages/diff/src/command_handlers.rs` | 5 | 22, 235, 236, 238, 247 |
| `packages/diff/src/policy.rs` | 1 | 659 |
| `packages/flywheel/src/command_handlers.rs` | 14 | 36, 167, 168, 170, 179, 474, 475, 478, 492, 559, 560, 567, 571, 576 |
| `packages/flywheel/src/config.rs` | 3 | 850, 864, 872 |
| `packages/flywheel/src/control.rs` | 17 | 20, 441, 492, 1591, 1592, 1608, 1609, 1615, 1629, 1672, 1673, 1679, 1691, 1771, 1772, 1804, 1897 |
| `packages/flywheel/src/cycle_time_health.rs` | 7 | 39, 2118, 2119, 2120, 2121, 2129, 2142 |
| `packages/flywheel/src/lib.rs` | 26 | 362, 365, 595, 612, 616, 620, 624, 629, 646, 647, 1019, 1020, 1022, 1052, 1053, 1067, 1070, 1084, 1119, 1120, 1121, 1252, 1278, 1280, 1294, 1295 |
| `packages/flywheel/src/merge_train/shell.rs` | 9 | 10, 1289, 1296, 1298, 1313, 1321, 1326, 1352, 1371 |
| `packages/flywheel/src/pure_store.rs` | 12 | 10, 385, 386, 429, 432, 436, 498, 562, 564, 600, 927, 929 |
| `packages/flywheel/src/source.rs` | 9 | 28, 267, 268, 334, 335, 362, 864, 891, 900 |
| `packages/knowledge/plugin.toml` | 1 | 62 |
| `packages/knowledge/src/memory.rs` | 2 | 124, 739 |
| `packages/knowledge/src/tools.rs` | 7 | 29, 343, 530, 533, 559, 1365, 1376 |
| `packages/media/src/plugin_rpc.rs` | 1 | 365 |
| `packages/services/Cargo.toml` | 2 | 113, 114 |
| `packages/services/plugin.toml` | 1 | 138 |
| `packages/services/src/command_handlers.rs` | 3 | 49, 549, 557 |
| `packages/services/src/computer_approval.rs` | 10 | 14, 15, 556, 562, 624, 625, 626, 629, 630, 637 |
| `packages/services/src/decision.rs` | 2 | 2806, 2808 |
| `packages/services/src/elevations.rs` | 1 | 2256 |
| `packages/services/src/inbox.rs` | 10 | 22, 1060, 1087, 1092, 1105, 1112, 1119, 1125, 1176, 1387 |
| `packages/services/src/rbac.rs` | 37 | 1, 31, 85, 169, 947, 1104, 1105, 1162, 1168, 1181, 1196, 1203, 1218, 1223, 1232, 1243, 1276, 1305, 1333, 1348, 1356, 1388, 1415, 1429, 1455, 1485, 1492, 1513, 1540, 1547, 1586, 1700, 1730, 1852, 1927, 1930, 1938 |
| `packages/services/src/rbac/commit_checks.rs` | 15 | 12, 394, 401, 491, 494, 503, 506, 533, 574, 751, 815, 1138, 1153, 1904, 1917 |
| `packages/services/src/rbac/inbox_guard.rs` | 22 | 12, 223, 381, 632, 635, 647, 663, 698, 699, 700, 702, 703, 754, 793, 796, 910, 1327, 1551, 1794, 1807, 1813, 1982 |
| `packages/services/src/rbac/members.rs` | 27 | 18, 19, 526, 531, 532, 534, 536, 537, 676, 678, 681, 698, 908, 922, 924, 938, 987, 990, 996, 1000, 1015, 1022, 1300, 1394, 1403, 1981, 1988 |
| `packages/services/src/rbac/ownership_batch.rs` | 9 | 9, 21, 165, 259, 279, 294, 366, 388, 440 |
| `packages/services/src/rbac/protected_roots.rs` | 17 | 21, 226, 236, 237, 355, 496, 497, 547, 705, 893, 900, 931, 981, 982, 989, 1067, 1074 |
| `packages/services/src/rbac/read_auth.rs` | 19 | 12, 106, 154, 228, 231, 242, 248, 446, 520, 531, 533, 535, 566, 572, 597, 739, 854, 1161, 1197 |
| `packages/services/src/services.rs` | 5 | 11, 821, 822, 851, 969 |
| `packages/services/src/settings/scopes.rs` | 35 | 35, 36, 120, 623, 840, 1122, 1123, 1181, 1182, 1229, 1240, 1271, 1273, 1290, 1298, 1302, 1357, 1358, 1362, 1363, 1364, 1382, 1387, 1388, 1389, 1395, 1401, 1413, 1485, 1487, 1488, 1518, 1636, 1653, 1669 |
| `packages/services/src/tool_access.rs` | 4 | 35, 36, 397, 1055 |
| `packages/services/src/tool_access_aod.rs` | 8 | 35, 36, 975, 1210, 1232, 1267, 1268, 1273 |
| `packages/skills/src/command_handlers.rs` | 3 | 11, 157, 167 |
| `packages/skills/src/store_migration.rs` | 4 | 9, 231, 232, 233 |
| `packages/swarm/Cargo.toml` | 2 | 160, 161 |
| `packages/swarm/src/actor_bridge/escalation.rs` | 14 | 19, 788, 795, 798, 799, 804, 810, 825, 826, 827, 836, 843, 855, 862 |
| `packages/swarm/src/actor_bridge/mod.rs` | 5 | 172, 176, 282, 1349, 1359 |
| `packages/swarm/src/actor_bridge/spawn_ext.rs` | 2 | 35, 81 |
| `packages/swarm/src/actors.rs` | 1 | 1059 |
| `packages/swarm/src/brief_policy.rs` | 2 | 299, 302 |
| `packages/swarm/src/channel_consolidate.rs` | 6 | 17, 20, 184, 192, 205, 206 |
| `packages/swarm/src/chat_digest.rs` | 7 | 613, 614, 718, 746, 757, 1067, 1075 |
| `packages/swarm/src/commit_policy.rs` | 34 | 21, 25, 123, 124, 132, 251, 262, 322, 328, 407, 408, 409, 412, 427, 436, 437, 438, 471, 475, 495, 533, 587, 591, 601, 612, 618, 673, 675, 724, 787, 804, 1207, 1208, 1221 |
| `packages/swarm/src/conversation.rs` | 11 | 14, 824, 825, 826, 829, 831, 834, 836, 1220, 1788, 1791 |
| `packages/swarm/src/edges.rs` | 3 | 20, 320, 361 |
| `packages/swarm/src/migrate.rs` | 11 | 31, 35, 403, 405, 1683, 1686, 1699, 1782, 1784, 1792, 1812 |
| `packages/swarm/src/reactions.rs` | 6 | 1769, 1787, 1794, 1795, 1803, 1809 |
| `packages/swarm/src/read_markers.rs` | 14 | 13, 18, 309, 315, 316, 327, 332, 432, 436, 441, 442, 453, 458, 551 |
| `packages/swarm/src/review_gate.rs` | 5 | 437, 439, 445, 548, 635 |
| `packages/swarm/src/store_host.rs` | 2 | 626, 774 |
| `packages/swarm/src/store_rules.rs` | 22 | 5, 12, 313, 318, 321, 374, 384, 687, 715, 720, 823, 829, 1059, 1073, 1148, 1159, 1171, 1214, 1235, 1270, 1271, 1282 |
| `packages/swarm/src/task_dispatch.rs` | 7 | 96, 3918, 3921, 3928, 3937, 3946, 16910 |
| `packages/swarm/src/test_store_host.rs` | 3 | 522, 527, 542 |
| `packages/swarm/src/tools/promote.rs` | 9 | 628, 635, 636, 883, 890, 898, 915, 922, 950 |
| `packages/swarm/src/waiting.rs` | 34 | 1500, 1503, 1507, 1531, 1534, 1563, 1566, 1572, 1581, 1598, 1600, 1606, 1617, 1620, 1623, 1631, 1641, 1700, 1705, 1714, 1720, 2400, 2410, 3238, 3242, 3265, 3425, 3432, 4344, 4361, 4365, 4417, 4420, 4425 |
| `packages/swarm/src/waiting_sync.rs` | 33 | 25, 1118, 1120, 1127, 1128, 1134, 1140, 1407, 1418, 1463, 1472, 2148, 2161, 2179, 3323, 3342, 3343, 3344, 3352, 3727, 3728, 3734, 3740, 3883, 3913, 3914, 3915, 3924, 4406, 4416, 4422, 4426, 4428 |
| `packages/tasks/src/after_commit.rs` | 15 | 132, 146, 166, 172, 175, 176, 186, 201, 211, 218, 238, 717, 731, 1164, 1173 |
| `packages/tasks/src/review.rs` | 3 | 18, 369, 378 |
| `packages/tasks/src/tools.rs` | 9 | 32, 36, 2069, 2086, 2175, 2177, 2185, 2199, 2212 |
| `packages/telemetry/Cargo.toml` | 2 | 37, 38 |
| `state/http/Cargo.toml` | 2 | 57, 58 |
| `state/http/src/audit_export.rs` | 6 | 31, 835, 847, 848, 849, 856 |
| `state/http/src/auth.rs` | 22 | 30, 36, 1961, 1965, 2013, 2014, 2046, 2055, 2146, 2149, 2153, 2154, 2158, 2233, 2237, 2251, 2263, 2273, 2290, 2478, 2546, 2636 |
| `state/http/src/device_auth_handlers.rs` | 15 | 7, 36, 111, 115, 122, 158, 159, 260, 278, 279, 626, 824, 908, 912, 1045 |
| `state/http/src/handlers.rs` | 5 | 6, 1323, 1335, 1663, 1679 |
| `state/http/src/invites.rs` | 4 | 29, 736, 1095, 1154 |
| `state/http/src/oidc.rs` | 6 | 142, 853, 1331, 1339, 1556, 1564 |
| `state/http/src/relay.rs` | 1 | 1781 |
| `state/http/src/scoped_tokens.rs` | 26 | 15, 36, 155, 686, 687, 708, 726, 734, 1191, 1203, 1241, 1450, 1467, 1487, 1519, 1606, 1684, 1685, 2193, 2198, 2208, 2226, 2379, 2387, 2426, 2434 |
| `state/http/src/scoped_tokens/revocation.rs` | 10 | 5, 7, 19, 91, 105, 107, 543, 544, 555, 563 |
| `state/http/src/scopes.rs` | 20 | 6, 20, 942, 947, 1040, 1043, 1044, 1065, 1067, 1069, 1073, 1115, 1119, 1120, 1165, 1207, 1254, 1258, 1330, 1334 |
| `state/http/src/sse.rs` | 2 | 1178, 1624 |
| `state/http/src/tailscale.rs` | 4 | 23, 2151, 2614, 2738 |
| `state/http/src/traces.rs` | 1 | 1213 |
| `state/postgres/Cargo.toml` | 2 | 50, 51 |
| `state/postgres/src/backend.rs` | 6 | 43, 48, 552, 574, 841, 1438 |
| `state/postgres/src/rpc_stdio.rs` | 23 | 29, 37, 1165, 1181, 1384, 1385, 1386, 1444, 1454, 1457, 1459, 1498, 1520, 1525, 1532, 1533, 1538, 1567, 1576, 1577, 2058, 2060, 2094 |
| `state/store/src/backend.rs` | 12 | 34, 267, 304, 350, 386, 389, 390, 397, 398, 399, 406, 407 |
| `state/store/src/hooks.rs` | 7 | 1500, 1501, 1675, 1705, 1724, 1763, 1765 |
| `state/store/src/hooks/after_loop.rs` | 1 | 992 |
| `state/store/src/lib.rs` | 2 | 68, 69 |
| `state/store/src/memory.rs` | 6 | 13, 1020, 1025, 1108, 1126, 1127 |
| `state/store/src/plugin_bridge.rs` | 9 | 545, 546, 547, 549, 711, 751, 752, 754, 766 |
| `state/store/src/policy.rs` | 28 | 100, 101, 614, 615, 623, 661, 676, 704, 728, 729, 774, 1456, 1484, 1496, 1770, 1771, 1776, 1777, 1889, 1890, 2035, 2072, 2160, 2180, 2195, 2265, 2287, 2339 |
| `state/store/src/policy/engine.rs` | 44 | 15, 320, 322, 328, 1026, 1053, 1086, 1106, 1117, 1133, 1161, 1165, 1170, 1172, 1176, 1177, 1189, 1210, 1216, 1343, 1348, 1356, 1381, 1415, 1434, 1443, 1448, 1450, 1452, 1458, 1624, 1625, 1682, 1691, 1701, 1714, 1822, 1825, 1842, 1855, 1861, 1868, 1882, 1888 |
| `state/store/src/policy/lease.rs` | 4 | 682, 702, 716, 722 |
| `state/store/src/policy/model.rs` | 3 | 258, 294, 966 |
| `state/store/src/policy/scope_rbac.rs` | 4 | 20, 868, 883, 2276 |
| `state/store/src/rpc.rs` | 5 | 312, 334, 335, 424, 425 |
| `state/store/src/rpc_server.rs` | 14 | 10, 13, 191, 192, 212, 213, 264, 265, 1125, 1905, 1913, 1916, 2028, 2031 |
| `state/store/src/rpc_server/auth.rs` | 45 | 9, 74, 180, 341, 342, 346, 347, 401, 403, 410, 415, 417, 420, 422, 425, 428, 430, 433, 435, 438, 443, 444, 449, 492, 507, 508, 620, 629, 631, 652, 653, 656, 657, 671, 672, 678, 679, 682, 704, 710, 713, 731, 743, 780, 809 |
| `state/store/src/rpc_server/read_policy.rs` | 27 | 6, 58, 1158, 1163, 1170, 1185, 1196, 1197, 1207, 1217, 1224, 1240, 1252, 1263, 1283, 1286, 1345, 1356, 1361, 1362, 1364, 1369, 1412, 1448, 1476, 1521, 1523 |
| `state/store/src/rpc_server/runners.rs` | 1 | 205 |
| `state/store/src/sqlite.rs` | 9 | 13, 1989, 2003, 2008, 2011, 3091, 3109, 3131, 3148 |
| `state/store/src/store.rs` | 20 | 980, 981, 991, 1002, 1003, 1012, 1013, 1015, 1016, 1017, 1018, 1024, 1027, 1056, 1057, 1058, 1078, 2297, 2311, 2313 |
| `tools/ci/file_failure_issue.py` | 1 | 374 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.11 `DEFAULT_HUMAN_PRINCIPAL` -- production (253 lines, 77 files)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Hits | Lines |
|---|---:|---|
| `agent/src/mcp_bridge.rs` | 1 | 44 |
| `agent/src/mcp_tools_lead.rs` | 1 | 974 |
| `agent/src/standing.rs` | 2 | 34, 2816 |
| `core/src/state/approval.rs` | 3 | 21, 1478, 1556 |
| `core/src/state/backend.rs` | 3 | 630, 632, 674 |
| `core/src/state/ext.rs` | 2 | 18, 720 |
| `core/src/state/helpers.rs` | 3 | 14, 90, 92 |
| `core/src/state/mod.rs` | 1 | 175 |
| `core/src/state/seam.rs` | 2 | 19, 1382 |
| `core/src/state/wire.rs` | 2 | 21, 388 |
| `imp/src/cli/scope.rs` | 2 | 26, 291 |
| `imp/src/state_migrate.rs` | 2 | 15, 787 |
| `imp/src/store_cli.rs` | 2 | 18, 177 |
| `imp/src/store_seed.rs` | 3 | 31, 1609, 1611 |
| `imp/src/store_server.rs` | 3 | 39, 814, 4029 |
| `imp/src/supervise/updater.rs` | 5 | 35, 386, 483, 754, 814 |
| `imp/src/swarm_store_host.rs` | 4 | 28, 438, 609, 622 |
| `packages/computer/src/command_handlers.rs` | 2 | 35, 214 |
| `packages/computer/src/host/approval.rs` | 2 | 21, 804 |
| `packages/cos/src/control.rs` | 3 | 34, 1854, 1868 |
| `packages/diff/src/command_handlers.rs` | 2 | 27, 239 |
| `packages/diff/src/policy.rs` | 2 | 32, 660 |
| `packages/flywheel/src/channel.rs` | 1 | 408 |
| `packages/flywheel/src/command_handlers.rs` | 4 | 42, 171, 495, 563 |
| `packages/flywheel/src/config.rs` | 3 | 7, 846, 867 |
| `packages/flywheel/src/merge_train/shell.rs` | 2 | 14, 1313 |
| `packages/flywheel/src/pure_store.rs` | 4 | 15, 437, 552, 561 |
| `packages/flywheel/src/source.rs` | 2 | 33, 763 |
| `packages/knowledge/src/tools.rs` | 3 | 33, 1363, 1400 |
| `packages/media/src/plugin_rpc.rs` | 2 | 24, 321 |
| `packages/services/src/command_handlers.rs` | 3 | 53, 546, 558 |
| `packages/services/src/computer_approval.rs` | 2 | 16, 588 |
| `packages/services/src/decision.rs` | 2 | 37, 2808 |
| `packages/services/src/inbox.rs` | 4 | 21, 1077, 1093, 1123 |
| `packages/services/src/rbac.rs` | 2 | 1161, 1915 |
| `packages/services/src/rbac/commit_checks.rs` | 8 | 17, 385, 396, 444, 468, 509, 521, 1898 |
| `packages/services/src/rbac/inbox_guard.rs` | 9 | 17, 329, 344, 349, 481, 635, 714, 1699, 1860 |
| `packages/services/src/rbac/members.rs` | 8 | 23, 181, 617, 683, 695, 704, 730, 935 |
| `packages/services/src/rbac/protected_roots.rs` | 4 | 22, 497, 900, 935 |
| `packages/services/src/rbac/read_auth.rs` | 4 | 15, 461, 524, 527 |
| `packages/services/src/settings/scopes.rs` | 2 | 37, 1517 |
| `packages/services/src/tool_access_aod.rs` | 2 | 39, 1206 |
| `packages/skills/src/command_handlers.rs` | 3 | 16, 152, 170 |
| `packages/skills/src/store_migration.rs` | 2 | 11, 251 |
| `packages/swarm/src/actor_bridge/escalation.rs` | 3 | 25, 795, 865 |
| `packages/swarm/src/actor_bridge/mod.rs` | 1 | 186 |
| `packages/swarm/src/brief_policy.rs` | 2 | 13, 298 |
| `packages/swarm/src/chat_digest.rs` | 2 | 9, 1074 |
| `packages/swarm/src/commit_policy.rs` | 5 | 23, 215, 265, 284, 334 |
| `packages/swarm/src/conversation.rs` | 4 | 16, 475, 1215, 1229 |
| `packages/swarm/src/migrate.rs` | 2 | 33, 1696 |
| `packages/swarm/src/reactions.rs` | 5 | 1791, 1794, 1799, 1803, 1811 |
| `packages/swarm/src/read_markers.rs` | 6 | 15, 327, 332, 432, 453, 458 |
| `packages/swarm/src/store_rules.rs` | 4 | 20, 344, 835, 857 |
| `packages/swarm/src/tools/promote.rs` | 2 | 23, 630 |
| `packages/swarm/src/waiting.rs` | 13 | 34, 1500, 1507, 1587, 1635, 1642, 1647, 1701, 1714, 1723, 1733, 3242, 4361 |
| `packages/swarm/src/waiting_sync.rs` | 6 | 37, 1080, 2185, 4416, 4426, 4431 |
| `packages/tasks/src/after_commit.rs` | 7 | 23, 160, 187, 1164, 1165, 1175, 1183 |
| `packages/tasks/src/review.rs` | 5 | 20, 375, 380, 389, 410 |
| `packages/tasks/src/tools.rs` | 2 | 39, 2209 |
| `state/http/src/audit_export.rs` | 2 | 29, 846 |
| `state/http/src/scoped_tokens/revocation.rs` | 2 | 22, 280 |
| `state/postgres/src/backend.rs` | 2 | 56, 844 |
| `state/postgres/src/migrate.rs` | 3 | 42, 2801, 2931 |
| `state/postgres/src/rpc_stdio.rs` | 3 | 54, 369, 1464 |
| `state/store/src/backend.rs` | 2 | 46, 312 |
| `state/store/src/conformance/checks.rs` | 1 | 1150 |
| `state/store/src/lib.rs` | 1 | 87 |
| `state/store/src/memory.rs` | 2 | 19, 1111 |
| `state/store/src/policy/engine.rs` | 11 | 23, 1013, 1023, 1315, 1348, 1357, 1633, 1650, 1664, 1869, 1874 |
| `state/store/src/policy/engine_rules.rs` | 2 | 29, 737 |
| `state/store/src/policy/scope_rbac.rs` | 2 | 26, 2277 |
| `state/store/src/rpc.rs` | 2 | 325, 352 |
| `state/store/src/rpc_server/auth.rs` | 2 | 13, 688 |
| `state/store/src/rpc_server/read_policy.rs` | 6 | 13, 896, 1233, 1371, 1401, 1480 |
| `state/store/src/sqlite.rs` | 10 | 22, 974, 986, 1417, 1421, 1425, 1429, 1433, 1437, 3094 |
| `state/store/src/store.rs` | 3 | 15, 977, 2322 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.12 `human:owner` -- production (118 lines, 60 files)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Hits | Lines |
|---|---:|---|
| `clients/mobile/ios/Sources/ImpromptuIOSCore/AppGroupDeltaCache.swift` | 1 | 349 |
| `clients/mobile/ios/Sources/ImpromptuIOSCore/InstanceRegistry.swift` | 2 | 24, 32 |
| `clients/mobile/rust/src/seed.rs` | 2 | 56, 59 |
| `clients/mobile/src/registry.ts` | 1 | 112 |
| `clients/web/components/decision_commit.ts` | 2 | 67, 873 |
| `core/src/state/wire.rs` | 1 | 21 |
| `imp/src/cli/lifecycle.rs` | 1 | 3905 |
| `imp/src/cli/state.rs` | 1 | 38 |
| `imp/src/store_cli.rs` | 1 | 39 |
| `imp/src/supervise.rs` | 3 | 506, 519, 592 |
| `imp/src/supervise/staging.rs` | 1 | 2512 |
| `imp/src/supervise/updater.rs` | 1 | 59 |
| `imp/src/wiring.rs` | 2 | 304, 308 |
| `imp/src/wiring/store_swarm.rs` | 2 | 994, 998 |
| `packages/computer/src/command_handlers.rs` | 1 | 216 |
| `packages/computer/src/contract.rs` | 1 | 758 |
| `packages/diff/src/command_handlers.rs` | 1 | 241 |
| `packages/flywheel/src/command_handlers.rs` | 1 | 173 |
| `packages/flywheel/src/config.rs` | 3 | 836, 838, 846 |
| `packages/flywheel/src/control.rs` | 3 | 37, 665, 1628 |
| `packages/flywheel/src/lib.rs` | 3 | 971, 1008, 1011 |
| `packages/flywheel/src/promote_train.rs` | 8 | 2063, 2183, 2186, 2199, 2202, 2216, 2942, 2943 |
| `packages/flywheel/src/source.rs` | 3 | 888, 890, 905 |
| `packages/flywheel/ui/flywheel_offline.ts` | 2 | 936, 966 |
| `packages/flywheel/ui/index.ts` | 5 | 838, 839, 842, 843, 857 |
| `packages/flywheel/ui/views/flywheel.view.json` | 1 | 40 |
| `packages/knowledge/src/tools.rs` | 1 | 1404 |
| `packages/services/src/command_handlers.rs` | 2 | 547, 559 |
| `packages/services/src/rbac.rs` | 1 | 1880 |
| `packages/services/src/rbac/commit_checks.rs` | 1 | 359 |
| `packages/services/src/settings/scopes.rs` | 3 | 728, 1156, 1159 |
| `packages/skills/src/command_handlers.rs` | 2 | 154, 172 |
| `packages/swarm/src/channel_consolidate.rs` | 1 | 463 |
| `packages/swarm/src/conversation.rs` | 2 | 603, 1215 |
| `packages/swarm/src/role_fork.rs` | 1 | 1739 |
| `packages/swarm/src/role_pool.rs` | 3 | 63, 66, 3177 |
| `packages/swarm/src/task_dispatch.rs` | 6 | 127, 3914, 3922, 3928, 3937, 3948 |
| `packages/swarm/src/task_shepherd.rs` | 1 | 1728 |
| `packages/swarm/src/waiting.rs` | 6 | 1018, 1019, 1533, 1599, 1743, 4348 |
| `packages/swarm/src/waiting_sync.rs` | 2 | 2181, 2183 |
| `packages/swarm/ui/agent_crud.ts` | 1 | 654 |
| `packages/swarm/ui/agent_sync.ts` | 2 | 253, 594 |
| `packages/swarm/ui/agents.ts` | 1 | 951 |
| `packages/swarm/ui/approval_bar.ts` | 1 | 969 |
| `packages/swarm/ui/channels.ts` | 1 | 1615 |
| `packages/swarm/ui/composer_audience.ts` | 4 | 56, 100, 313, 379 |
| `packages/swarm/ui/multi_space.ts` | 1 | 547 |
| `packages/swarm/ui/outbox.ts` | 2 | 1114, 1118 |
| `packages/swarm/ui/role_pool.ts` | 1 | 1011 |
| `packages/swarm/ui/swarm_direct.ts` | 1 | 1274 |
| `packages/swarm/ui/tokens.ts` | 1 | 132 |
| `packages/tasks/ui/index.ts` | 1 | 6906 |
| `packages/views/src/lifecycle.rs` | 1 | 183 |
| `packages/views/ui/views_inspector.ts` | 1 | 234 |
| `packages/views/ui/views_model.ts` | 2 | 661, 1049 |
| `packages/views/ui/views_types.ts` | 6 | 1827, 2025, 2094, 2123, 2202, 2355 |
| `packages/workbench/ui/offline_cache.ts` | 1 | 402 |
| `state/http/src/device_auth_handlers.rs` | 1 | 184 |
| `state/store/src/policy/engine.rs` | 2 | 1016, 1017 |
| `state/store/src/sqlite.rs` | 2 | 1052, 1414 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.13 `state:human:` -- production (31 lines, 14 files)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Hits | Lines |
|---|---:|---|
| `core/src/state/helpers.rs` | 1 | 100 |
| `imp/src/store_seed.rs` | 2 | 379, 1043 |
| `packages/flywheel/src/lib.rs` | 1 | 1008 |
| `packages/flywheel/src/promote_train.rs` | 1 | 2216 |
| `packages/flywheel/ui/flywheel_offline.ts` | 2 | 936, 966 |
| `packages/flywheel/ui/index.ts` | 5 | 838, 839, 842, 843, 857 |
| `packages/flywheel/ui/views/flywheel.view.json` | 1 | 40 |
| `packages/services/src/settings/scopes.rs` | 7 | 4, 48, 189, 481, 709, 724, 749 |
| `packages/swarm/src/role_pool.rs` | 2 | 63, 66 |
| `packages/swarm/src/task_dispatch.rs` | 3 | 127, 3914, 3937 |
| `packages/swarm/ui/agent_sync.ts` | 2 | 253, 594 |
| `packages/swarm/ui/swarm_direct.ts` | 1 | 1274 |
| `packages/workbench/ui/direct_store.ts` | 2 | 1919, 2053 |
| `state/store/src/policy.rs` | 1 | 558 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.14 `store:meta` -- production (63 lines, 31 files)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| File | Hits | Lines |
|---|---:|---|
| `core/src/state/approval.rs` | 2 | 318, 328 |
| `core/src/state/seam.rs` | 8 | 59, 1259, 1261, 1299, 1307, 1364, 1406, 1467 |
| `imp/src/store_seed.rs` | 1 | 1634 |
| `imp/src/swarm_store_host.rs` | 2 | 359, 781 |
| `packages/automations/src/lib.rs` | 1 | 600 |
| `packages/services/src/computer_approval.rs` | 1 | 609 |
| `packages/services/src/inbox.rs` | 1 | 1384 |
| `packages/services/src/rbac/commit_checks.rs` | 1 | 358 |
| `packages/services/src/rbac/read_auth.rs` | 3 | 2, 164, 237 |
| `packages/services/src/services.rs` | 1 | 819 |
| `packages/services/src/settings/scopes.rs` | 3 | 8, 839, 1153 |
| `packages/skills/src/plugin.rs` | 1 | 652 |
| `packages/swarm/src/chat_digest.rs` | 2 | 570, 581 |
| `packages/swarm/src/commit_policy.rs` | 2 | 122, 253 |
| `packages/swarm/src/store_rules.rs` | 3 | 758, 767, 1254 |
| `packages/tasks/src/after_commit.rs` | 1 | 141 |
| `packages/views/src/tools.rs` | 1 | 1466 |
| `state/postgres/src/backend.rs` | 1 | 1441 |
| `state/postgres/src/rpc_stdio.rs` | 1 | 1516 |
| `state/store/src/adapter.rs` | 1 | 1135 |
| `state/store/src/backend.rs` | 3 | 276, 305, 378 |
| `state/store/src/hooks.rs` | 1 | 1761 |
| `state/store/src/hooks/after_loop.rs` | 1 | 944 |
| `state/store/src/plugin_bridge.rs` | 2 | 646, 729 |
| `state/store/src/policy.rs` | 5 | 553, 555, 626, 1769, 1774 |
| `state/store/src/policy/engine.rs` | 1 | 1880 |
| `state/store/src/policy/model.rs` | 3 | 64, 68, 94 |
| `state/store/src/rpc_server/auth.rs` | 3 | 433, 718, 719 |
| `state/store/src/rpc_server/read_policy.rs` | 1 | 1855 |
| `state/store/src/sqlite.rs` | 1 | 1997 |
| `state/store/src/store.rs` | 5 | 978, 983, 984, 986, 989 |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

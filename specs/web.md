---
title: Replaceable Web Plugin & Network-Policy Governance
status: draft
summary: Replaceable out-of-process web plugin and swappable network-policy egress.
updated: 2026-12-30
---

# Replaceable Web Plugin & Network-Policy Governance

Architecture, wire-contract, and security specification for a first-party
out-of-process `packages/web` plugin (`Web`, `core::rpc` v1) and a
decoupled, user-replaceable `web_policy` network-policy group. Operators can
tune declarative egress rules live in config/Settings or swap out `web_policy`,
`web`, or both with any out-of-process `plugin.toml` in any language, with
**zero edits or
baked-in policy in `core/` or `imp/`**.

Status: **Draft** — design specification only. All new crates, RPC methods,
event topics, tools, and config keys below are **proposed**; no runtime code
ships with this draft.

Pair with `specs/concentric-trust-rings.md`, `specs/trust.md`,
`specs/tool-access.md`, `specs/self-hosting-tiers.md`, `specs/agent-types.md`,
`specs/flywheel-media.md`, and `skills/create-package/SKILL.md`.

--------------------------------------------------------------------------------

## Executive Summary

1.  **Why now:** Shell commands currently default to a binary
    `network_namespace = true` (`packages/shell/src/sandbox.rs`) that blocks all
    network interfaces (including `lo`), while no general read-only web tool
    exists. Flipping `network_namespace = false` unblocks research and builds
    but leaves shell egress wide open to exfiltration and unintended writes.
2.  **Capability != policy:** `packages/web` (`impromptu_web`, binary
    `impromptu-web`) ships two independently toggleable `[[groups]]`: `web`
    (`kind = "capability"`, `pub struct Web`: `web_fetch`, pluggable
    `web_search`, and opt-in `web_request`) and `web_policy` (`kind = "policy"`,
    `pub struct WebPolicy`, `requires = []`, `Func`-only hook). It stays
    strictly distinct from `packages/net` (inbound `/events` webhooks and
    outbound `core::emit` event transport).
3.  **One replaceable egress contract:** Every outbound hop from `web` and (in
    M3) the `safe_shell` host egress proxy evaluates the same versioned
    `web.egress.before` -> `web.egress.decision` contract (`schema_version = 1`)
    in two phases (`pre_dns` and `post_dns`). Replacing `web_policy` governs
    both web tools and shell egress simultaneously.
4.  **Safe, fail-closed defaults:** Read-only `GET`/`HEAD` over HTTPS,
    `mode = "allowlist"`, two-phase DNS-pinned SSRF blocking on every redirect
    hop, zero ambient cookies/credentials, strict byte/time/redirect/port/rate
    caps, CSPRNG-nonced `<untrusted_web>` framing, and redacted
    `trace.web_egress` audit rows in `TraceDb`. Missing, crashed, timed-out, or
    all-abstaining policy hooks always **fail closed** (`deny`).
5.  **On-demand elevation & shell parity:** Un-allowlisted domains return
    `escalate` and flow into
    `request_tool_access(action="net", target="<domain>", ttl_secs=...)` (fixing
    five verified gaps across `packages/services/` (§5.2)). `safe_shell` moves
    to
    tiered `egress = "none" | "policy" | "full"`, and
    `packages/services/src/wait_race.rs` adopts the exact same `SafeShell`
    guards
    and sandbox wrapper so `wait(commands=...)` cannot bypass egress.

--------------------------------------------------------------------------------

## 1. Repository Baseline & Non-Goals

### 1.1 Verified Existing Seams

Checked directly against the repository on `2026-12-22`:

-   **`packages/net/` (event transport, not web browsing):**
    `packages/net/plugin.toml` defines `net` (`kind = "capability"`,
    `emit_schemes = ["http", "https", "ws", "wss"]`, inbound HTTP `/events` and
    Unix-socket listener, outbound `emit_event` with `emit_tool = false`) and
    `safe_net` (`kind = "policy"`, `requires = ["net"]`, priority `-50` on
    `tool.call` and `net.request.before`). `packages/net/src/policy.rs`
    implements `SafeNet::check_target`, `SafeNet::check_ip`, and
    `SafeNet::resolve_and_check_target` (including IPv4-mapped, `::/96`, NAT64
    `64:ff9b::/96`, and 6to4 `2002::/16` unwrapping). On `net.request.before`,
    `SafeNet` checks only the lexical URL, treats empty `allow_hosts = []` as
    allow-all-public, and `packages/net/src/plugin.rs` disables `safe_net`
    whenever `net` is disabled.
-   **`packages/flywheel/src/media/http.rs` (prior art):** `SafeMediaHttp`
    already uses `reqwest::Client::builder()` with `redirect(Policy::none())`,
    `no_proxy()`, and a custom `dns_resolver` (`PinnedOnlyResolver`), plus
    per-host semaphores and `HttpRequestBudget`.
    `packages/flywheel/src/media/distill.rs` wraps external text in
    CSPRNG-nonced
    `<untrusted_media nonce="...">` tags.
-   **`packages/shell/` (blunt binary netns):** `SandboxConfig`
    (`packages/shell/src/sandbox.rs`) defaults to `network_namespace = true`,
    `require_network_namespace = false`, `strict = false`, wrapping commands in
    `unshare --user [--map-current-user] --net`. When `network_namespace_ok` is
    `false` (non-Linux or restricted containers), it calls
    `warn_ring3b_fallback_once` (`ring3b_network_namespace_fallback`) and runs
    without `CLONE_NEWNET` unless `require_network_namespace || strict`.
    `SafeShell` (`packages/shell/src/policy.rs`) exposes `would_refuse` and
    `ShellSandbox::wrap` (kill guard, credential guard, `workspace_jail`,
    `allow_prefixes`, `deny_prefixes`, `sandbox`).
-   **`packages/services/src/wait_race.rs` (containment gap):**
    `validate_command` checks only non-empty text and `check_credential_path`.
    `wait_race` then spawns `Command::new("bash").args(["-c", &cmd_str])`
    directly via `run_command_pgid`, bypassing `SafeShell`'s `kill_guard`,
    `workspace_jail`, prefix lists, and `SandboxConfig` (no `unshare --net`, no
    `prlimit`). `extract_tool_resource_access` also ignores `wait`.
    `packages/services/Cargo.toml` already depends on `impromptu_shell`, so
    closing this gap adds zero sibling crate edges.
-   **`packages/services/` (policy, AoD, RBAC, `AutoMode`, contracts):**
    -   `ToolPolicy` (`packages/services/src/policy/plugin.rs`) runs at priority
        `-100`, tracks `STATE_POLICY_TAINT` (`"policy.taint"`), and blocks all
        non-`Read` tools (except `return_output`) when `app.tainted` is `true`
        (`packages/services/src/policy/mod.rs`).
    -   `policy_resources.rs` already maps `web_fetch` (not `web_search` or
        `web_request`) to `ResourceAction::Net` and parses `net:<domain>` in
        `ResourceScopeRule::parse`, but `extract_host` is lexical and
        `domain_matches` falls back to broad `glob_match`.
    -   `tool_access_aod.rs` implements `request_tool_access` (`allow_once`,
        `allow_session`, `amend`, `deny`, plus `Inbox` fallback on `NO_TTY`)
        backed by `tool_grants` (`tool_access.rs`, `revoke_tool_grant`) and
        `SessionGrantCache`. Five concrete `action = "net"` gaps are detailed in
        §5.2.
    -   `elevations.rs` defines `eval_rbac_runtime_allow_at` (explicit `Deny`
        `ToolGrant` beats `Allow` and `Elevation`; Tier 3 and tainted turns
        never unlock non-`Read`), `MAX_ELEVATION_TTL_MS` (4 h), and
        `MAX_ONE_SHOT_ELEVATION_TTL_MS` (30 min).
    -   `policy/auto_mode.rs` lists `web_fetch` in `EXTERNAL_READ_TOOLS` (not
        `web_search` or `web_request`), reads `policy.untrusted_sources`,
        supports `never_auto_approve_tools`, and writes append-only
        `policy_audit` rows (enforced in `packages/services/src/rbac.rs`).
    -   `contracts/` (`ContractGraph::check`, `check_event_schemas`,
        `arch_gates.rs`) enforces `duplicate_owner` (enabled groups only),
        `missing_requires`, `dangling_on`, `orphan_emit` (skipping `trace.*` and
        `lifecycle_emits`), `SchemaMismatch`, **G1** (L2 plugins depend only on
        `impromptu_core` and `L1_SUBSTRATE_CRATES`: `impromptu_turn`,
        `impromptu_store`, `impromptu_workspace`), and **G2/G9** (every OSS
        `packages/<name>/plugin.toml` is either in `imp/src/builtins.rs` or sets
        `distribution = "external-only"`).
-   **`core/src/plugin/` & `packages/turn/` (RPC & manifest seams):**
    -   `canonical_tool_ui_family` (`core/src/plugin/protocol.rs`) already maps
        `web_fetch` -> `"fetch"` and `web_search` -> `"web_search"`.
    -   `event/emit` is a one-way notification (`core/src/plugin/mod.rs`),
        whereas `RuntimeBridge::host_rpc_registrar()` (`HostBridges.extra_rpcs`)
        lets `TurnRuntimeBridge` (`packages/turn/src/plugin/bridge.rs`) register
        synchronous host reverse-RPCs with zero `core/` or `imp/` edits.
    -   `RpcPeer` (`core/src/rpc/transport/mod.rs`, `loop_io.rs`) is full-duplex
        and dispatches requests concurrently in a `JoinSet`.
    -   `packages/turn/src/plugin/rpc.rs` types `EventHandleResult.decision` as
        `Option<StepDecision>` (unlike `core`'s raw `Option<Value>`), while
        `EventHandleResult.emit` (`Vec<EmitMsg>`) passes arbitrary
        `emit_allow`-checked JSON payloads into `Output.emit`
        (`packages/turn/src/plugin/emit.rs`).
    -   `EventEnvelope.trusted` forwards `FORWARDED_TRUSTED_KEYS` (`principal`,
        `agent_id`, `spawn_id`, `role`, `trace_id`, etc.) out of band from
        `Context::trusted()` (`packages/turn/src/plugin/runtime/tool_proxy.rs`).
    -   `PluginManifest` (`core/src/plugin/manifest.rs`) already supports
        `contracts: BTreeMap<String, u32>` and `event_schemas`. Because
        `plugin_level_disabled_in_config` returns `false` when a `[[groups]]`
        entry shares `spec.name`, disabling `[plugins.web]` disables only the
        `web` group and keeps `web_policy` enabled.
    -   `scoped_overlay_entry` (`core/src/plugin/manifest.rs`) overlays
        `[roles.<role>.plugins.<group>]` (not `[agents.<id>.plugins.<group>]`),
        while `packages/services/src/policy/mod.rs` resolves
        `[agents.<id>.tool_policy]` with monotonic `narrow_with` and rejects
        same-ID `[roles.<id>]` + `[agents.<id>]` pairs.
    -   `PluginPolicyConfig` defaults `grant_manifest = false` and has no
        `replace` field yet (proposed in `specs/concentric-trust-rings.md` §2).
-   **`packages/tape/` & `Cargo.toml`:** `packages/tape/plugin.toml` already
    subscribes to `trace.*` and records into `TraceDb` (`agent_traces` in
    `packages/tape/src/trace_db.rs`). `Cargo.toml` already ships `reqwest`
    `0.13`, `axum` `0.8`, `flate2` `1`, `sha2` `0.10`, `nix` `0.31`, and `tokio`
    `1`; `tools/verify/doctor.sh` enforces `MAX_WORKSPACE_EXTERNAL_CRATES = 38`.

### 1.2 Non-Goals

-   **No `core/` or `imp/` edits:** Neither this spec nor `M1`–`M3` alters
    `core/` or `imp/`. Optional default bundling in `imp/src/builtins.rs` and
    `imp/src/default_config.rs` is a separate owner-approved step
    (`IMPROMPTU_OWNER_APPROVED_CORE=1`; see §7 and §8).
-   **No headless browser / JS execution:** `web_fetch` retrieves HTTP resources
    only; browser automation belongs in a separate plugin or custom `web`
    replacement.
-   **No default TLS MITM CA:** Impromptu does not mint or trust a local root CA
    to decrypt shell `CONNECT` tunnels. Operators needing HTTPS body/path
    inspection for shell traffic point `route.upstream_proxy` at their own
    TLS-inspecting proxy (§6.2).
-   **No hand-rolled HTTP or socket stacks:** Implementations use `reqwest`,
    `axum`, and audited HTTP crates (e.g., `hyper`/`hyper-util`) — never raw
    `TcpStream`/`TcpListener` HTTP/1.1 parsers or `curl` subprocess wrappers.
-   **No replacing `packages/net`:** Inbound `/events` listeners, Unix-socket
    ingress, `SourceWatchdog`, and `core::emit` `http(s)://`/`ws(s)://` schemes
    stay owned by `packages/net`.

--------------------------------------------------------------------------------

## 2. Architecture & Trust-Ring Placement

### 2.1 `packages/web` vs. `packages/net`

<!-- mdformat off(reason: standard GFM table rendering) -->

| Aspect | `packages/net` | `packages/web` (proposed) |
|---|---|---|
| Role | Event ingress & `emit` bus | Agent web I/O & egress policy |
| Groups | `net`, `safe_net` | `web`, `web_policy` |
| `emit_schemes` | `http`, `https`, `ws`, `wss` | None (no `duplicate_owner`) |
| Tools | `emit_event` (opt-in) | `web_fetch`, `web_search`, `web_request` |
| Policy event | `net.request.before` | `web.egress.before` |
| Policy `requires` | `["net"]` | `[]` (standalone-capable) |
| Empty allowlist | Allow all public hosts | `escalate` (`allowlist` mode) |

<!-- mdformat on -->

Keeping `web.egress.before` separate from `net.request.before` avoids breaking
existing webhook `safe_net.allow_hosts` configs and lets `web_policy` enforce
two-phase (`pre_dns`/`post_dns`) structured verdicts without altering `SafeNet`.
Future consolidation is tracked in §8.

### 2.2 Plugin Layout, Groups & DAG

`packages/web/` follows `skills/create-package/SKILL.md`:

-   Crate `impromptu_web` (`[features] default = []`), binary `impromptu-web`,
    built on `impromptu_turn::plugin::PluginBuilder` (no custom `src/rpc.rs`).
-   Workspace dependencies: **only** `impromptu_core` and `impromptu_turn` (plus
    existing `reqwest`, `flate2`, `sha2`, `serde`, `serde_json`, `schemars`,
    `tokio`, `tokio-util`). Zero L2 sibling edges (satisfies G1).
-   Manifest sets `distribution = "external-only"` (satisfies G2/G9 with zero
    `imp/` edits), `rpc_version = 1`, `handshake = true`, and
    `[contracts] "web.egress" = 1`.
-   Two independent `[[groups]]` (both `scope = "agent"`,
    `default_enabled = true`, `pinned = false`):
    1.  **`web` (`kind = "capability"`, `pub struct Web`):** Owns `web_fetch`,
        `web_search`, and opt-in `web_request`. Declares
        `emits = ["web.egress.before", "web.search.before", "trace.web_egress"]`
        and `lifecycle_emits = ["web.search.before"]`. `web.egress.before` is
        intentionally **not** in `lifecycle_emits`, so `ContractGraph::check()`
        flags `orphan_emit` when `web_policy` is disabled with no replacement
        subscriber. Never depends on `WebPolicy` or reads
        `[plugins.web_policy]`.
    2.  **`web_policy` (`kind = "policy"`, `pub struct WebPolicy`):** Pure
        `Func`-only policy group (`tools = []`, `requires = []`). Declares
        `on = ["web.egress.before"]`, `emits = ["web.egress.decision"]`,
        `lifecycle_emits = ["web.egress.decision"]`, and a blocking callback
        (`priority = -50`, `timeout_ms = 2000`, `state = "none"`,
        `on_timeout = "fail_closed"`). Unlike `packages/net/src/plugin.rs`,
        `impromptu-web` initializes `web_policy` **independently** of whether
        `web` is enabled, and returns only active groups' tools/callbacks in
        `HelloReply` and `ConfigReloadResult` (matching
        `core/src/plugin/prepare.rs` `reloadable_callbacks` handling).
-   **Capabilities:** `allow = ["tools", "events.blocking", "events.emit"]`,
    `emit_allow = ["web.egress.before", "web.egress.decision",
    "web.search.before", "trace.web_egress"]`, `allow_in_subagent = true`.
    `packages/web` deliberately does **not** request `tools.invoke`, `tables`,
    or
    `state = "full"`.

### 2.3 Concentric Trust-Ring Mapping

Aligned with `specs/concentric-trust-rings.md`:

-   **Ring 0 (`core/`):** Untouched. Provides `core::rpc` v1,
    `HostBridges.extra_rpcs`, `EventEnvelope`, `PluginPolicyConfig`, and
    `CapabilitySet`.
-   **Ring 1 (1P plugins):** `packages/turn` exposes a generic, domain-free
    `event/preflight` reverse-RPC; `packages/services` installs the host egress
    coordinator (RBAC/grant stamping, deterministic merge, audit);
    `packages/web`
    supplies default `web` and `web_policy`; `packages/shell` supplies the
    `safe_shell` egress proxy. Downstream distributions (Ring 1b) may ship
    custom `web` or `web_policy` bundles in their `BundleCatalog`.
-   **Ring 2 (3P plugins):** External drop-in out-of-process `plugin.toml`
    replacements
    default to `grant_manifest = false` and `allow_in_subagent = false`. They
    gain `events.blocking` / `events.emit` (or `tools`) only via explicit Ring
    3a operator grants in `[plugins.<name>]`. They cannot bypass the Ring 1 host
    floor (`ToolPolicy`, RBAC, explicit `Deny` grants, Tier 3).
-   **Ring 3a (operator):** Owns `[plugins.web]`, `[plugins.web_policy]`,
    `[plugins].paths`, group toggles, and `Inbox` AoD approvals. Editing these
    settings is **Tier 3 / owner-only** (`specs/tool-access.md` §2) and never
    grantable to agents.
-   **Ring 3b (workspace/repo):** Untrusted repo-local `.impromptu/` files,
    `AGENTS.md`, and `SKILL.md` can **never** install an egress policy plugin,
    disable `web_policy`, or widen `allow_hosts` / `egress` mode.

### 2.4 Data Flow & Synchronous `event/preflight` Bridge

Because `core`'s `event/emit` is fire-and-forget, `TurnRuntimeBridge`
(`packages/turn/src/plugin/bridge.rs`) registers one generic, domain-free
reverse-RPC, `event/preflight`, via `host_rpc_registrar()` (zero `core/` or
`imp/` edits):

-   **Authorization:** Requires `Capability::EventsEmit`, `kind` ending in
    `.before`, and `kind` matching `spec.emit_allow` (reusing
    `validate_emit_allowed`). Uses a lightweight `ContextPreflightBridge` scoped
    to the active tool session (never granting `tools.invoke`).
-   **Coordinator hook:** `packages/services` registers an `EventPreflightHook`
    for `web.egress.before` on `Context` inside `AgentServices::init`. It
    overwrites `caller` and `grants` from trusted host state, enforces the
    priority `-100` floor, invokes all matching `Func`s in ascending `priority`
    order (ties broken by `func.name`), collects `web.egress.decision` items
    from `Output.emit` (without pushing them onto the turn queue), merges them
    (§3.4), emits `trace.web_egress`, and returns the composed `EgressDecision`.
-   **Concurrency note:** `impromptu-web` uses `RpcPeer`'s concurrent `JoinSet`,
    so an in-flight `tools/call` (`web_fetch`) can await `event/preflight` while
    `web_policy` handles the resulting `event/handle` in the same binary. A
    custom **single-threaded** policy-only plugin only receives `event/handle`
    and needs no concurrency. A custom plugin bundling *both* `web` and
    `web_policy` in one process must multiplex stdio or split into two processes
    to avoid self-deadlock.

```text
  web (out-of-process) or shell proxy (out-of-process / wait_race in-proc)
    │  1. event/preflight("web.egress.before", phase="pre_dns")
    ▼
  TurnRuntimeBridge ──▶ services EventPreflightHook (priority -100)
                          ├─ overwrite caller + taint + active grants
                          ├─ check ToolPolicy / RBAC / Deny ToolGrants
                          ├─ invoke matching Funcs via event/handle
                          │    (web_policy OR custom out-of-process plugin(s))
                          ├─ merge web.egress.decision (fail closed)
                          └─ emit redacted trace.web_egress ──▶ Tape/TraceDb
    │  2. if allow (no upstream_proxy): resolve DNS, repeat phase="post_dns"
    │  3. if allow: dial pinned_ips only (no redirects); repeat per hop
    ▼
  Remote origin (or operator-allowlisted upstream_proxy)
```

### 2.5 `web` Capability Tools & Pluggable Search Seam

<!-- mdformat off(reason: standard GFM table rendering) -->

| Tool | `DoorClass` | Default | Purpose |
|---|---|---|---|
| `web_fetch` | `read` | Enabled | `GET`/`HEAD` fetch, DNS-pinned, framed |
| `web_search` | `read` | `provider = "none"` | Pluggable search, framed |
| `web_request` | `one_way` | Disabled | Opt-in `POST`/`PUT`/`PATCH`/`DELETE` |

<!-- mdformat on -->

-   **`web_fetch`:** Args: `url` (required), `method` (`"GET" | "HEAD"`, default
    `"GET"`), `headers` (optional map restricted to `accept`, `accept-language`,
    `if-none-match`, `if-modified-since`, `range`), `max_bytes` (optional,
    clamped to ceiling), `timeout_secs` (optional, clamped to ceiling), `format`
    (`"text" | "markdown" | "raw"`, default `"text"`). Returns JSON: `status`,
    `final_url`, `redirect_chain`, `content_type`, `bytes_read`, `truncated`,
    `sha256`, `etag`, `last_modified`, `untrusted: true`, `nonce`, and framed
    `body` (binary MIME types omit `body` and return metadata + `sha256` only).
-   **`web_search` (pluggable provider seam):** Args: `query` (required,
    `1..=512` bytes default), `max_results` (`1..=20`, default `5`), `domains`
    (optional filter hint). Impromptu ships zero baked-in vendor search keys;
    `[plugins.web.search].provider` selects:
    1.  `"none"` (default): `tools/call` fails closed with
        `RpcErrorCode::Forbidden` (`-32001`). Because `imp pkg check --live`
        (`imp/src/cli/plugin_check.rs`, `diff_tools`) enforces bidirectional
        parity between `plugin.toml` `[[tools]]` and `tools/list`,
        `impromptu-web` always returns all declared `[[tools]]` from
        `tools/list`; hide unconfigured `web_search` (and disabled
        `web_request`) from model `tool_specs` via `ToolPolicy.deny` or a
        `default_enabled = false` opt-in group without dropping them from
        `tools/list`.
    2.  `"http_json"`: Generic `reqwest` adapter for any JSON search endpoint
        (e.g., self-hosted SearXNG or a REST search API), configured with
        `endpoint`, `query_param`, `auth_header`, `api_key_env` (or `api_key`
        marked `"x-secret" = true`, mutually exclusive; never in `argv` or
        logs), `results_pointer`, and `timeout_secs`. Every query passes through
        `web.egress.before` with `origin = "web_search"` (including
        `query_bytes`, `query_sha256`, and optional `body_preview` of the query
        when `dlp_preview_bytes > 0`).
    3.  `"hook"`: Dispatches `web.search.before` via `event/preflight` to a
        separate out-of-process search-provider plugin (e.g., an intranet index
        or custom
        vendor SDK) that emits `web.search.results`
        (`{ request_id, results: [{ title, url, snippet, published_at }] }`).
        The provider routes any outbound HTTP it makes through
        `web.egress.before`; `web` caps count/bytes and frames all fields in
        `<untrusted_web>`. Operators may also swap the whole `web` group or
        expose `mcp__<server>__web_search` (already mapped to `"web_search"` by
        `resolve_tool_ui_renderer`).
-   **`web_request` (opt-in mutations):** Enabled only when
    `[plugins.web].enable_mutations = true` (otherwise fails closed with
    `RpcErrorCode::Forbidden`, mirroring opt-in `net.emit_tool` while staying
    listed in `tools/list` for `diff_tools` parity). Classified
    `DoorClass::OneWay` — **never** `DoorClass::TwoWay`, because unlike local
    reversible `edit_file` or `node_put`, transmitted bytes and remote mutations
    cannot be undone once they leave the host. Args: `url`, `method`
    (`"POST" | "PUT" | "PATCH" | "DELETE"`), `headers` (policy-gated; never
    `host`, `cookie`, or hop-by-hop), `content_type`, `body` (UTF-8 string or
    bounded base64), `timeout_secs`. Default `max_redirects = 0`; never replays
    a body or credentials across origins on `307`/`308`.

--------------------------------------------------------------------------------

## 3. Replacement & Customization Contract

Operators customize egress in two ways — without editing `core/`, `imp/`, or
sibling plugins: **(a)** declarative hot-reloadable config, or **(b)** dropping
in a replacement (or stacked) out-of-process `plugin.toml` in any language.

### 3.1 Declarative Config & Hot-Reloadable Overrides

Both groups expose `[groups.config_schema]` with `additionalProperties = false`
so Settings (`packages/services/src/settings.rs`) renders typed controls and
`config/reload` applies changes live without restarting agents. All `web_policy`
fields carry `"x-reload" = "hot"`; security-widening fields carry
`"x-door" = "one-way"`; secrets in `[plugins.web]` carry `"x-secret" = true`.

```toml
[plugins.web]
enable_mutations = false
connect_timeout_ms = 5000
timeout_ms = 15000
max_response_bytes = 2097152
max_inline_bytes = 65536
max_redirects = 5
dlp_preview_bytes = 0
allowed_upstream_proxies = ["http://proxy.example.org:3128"]

[plugins.web.search]
provider = "http_json"
endpoint = "https://search.example.org/search"
query_param = "q"
auth_header = "Authorization"
api_key_env = "WEB_SEARCH_API_KEY"

[plugins.web.tls_profiles.intranet]
ca_bundle_path = "/etc/impromptu/intranet-ca.pem"

[plugins.web.auth_profiles.intranet_ro]
header = "Authorization"
token_env = "INTRANET_RO_TOKEN"
allowed_hosts = ["wiki.internal.example"]

[plugins.web_policy]
mode = "allowlist" # "allowlist" | "open" | "deny_all"
allow_hosts = [
  "github.com",
  "raw.githubusercontent.com",
  "docs.rs",
  "crates.io",
  "search.example.org",
]
deny_hosts = ["*.pastebin.example"]
allow_connect_hosts = ["github.com", "crates.io", "static.crates.io"]
allow_cidrs = []
deny_cidrs = []
deny_private_cidrs = true
deny_metadata = true
allow_http = false
allow_ports = [443]
allow_methods = ["GET", "HEAD"]
max_url_bytes = 2048
max_query_bytes = 1024
tainted_max_query_bytes = 256
max_request_body_bytes = 0
max_tunnel_upload_bytes = 1048576
max_tunnel_download_bytes = 104857600
max_requests_per_min = 60
max_requests_per_host_per_min = 20
max_requests_per_turn = 30
max_concurrent_per_host = 4
max_concurrent_total = 16
taint_mode = "source_only" # "source_only" | "strict_turn"
honor_net_grants = true
max_net_grant_ttl_secs = 14400

# Per-role and per-agent overrides (keyed on host-stamped caller identity).
[plugins.web_policy.roles.reviewer]
mode = "deny_all"

[plugins.web_policy.roles.worker]
extra_allow_hosts = ["pypi.org", "files.pythonhosted.org"]

[plugins.web_policy.agents.researcher]
extra_allow_hosts = ["arxiv.org"]
taint_mode = "strict_turn"
```

**Per-role & per-agent resolution (zero `core/` edits):**

-   `web_policy` resolves `base` -> `roles.<caller.role>` ->
    `agents.<caller.agent_id>` (matching `caller.principal` with or without
    `agent:` prefix) using **only** host-stamped `caller` fields.
-   `deny_hosts` and `deny_cidrs` always **union**; `deny_metadata = true` and
    `deny_private_cidrs = true` cannot be weakened by a role/agent block (only
    explicit `allow_cidrs` waives private CIDRs, never metadata). `allow_hosts`
    in a role/agent block replaces the base list; `extra_allow_hosts` appends to
    it. Numeric caps take the stricter (`min`) value unless `base` omits a cap,
    and `taint_mode` only tightens (`strict_turn` beats `source_only`).
-   Existing `[roles.<role>.plugins.web_policy]` overlays also work via
    `core/src/plugin/manifest.rs`, with two caveats: (1) `core`'s object merge
    replaces arrays rather than unioning `deny_hosts`, and (2) `core` does not
    yet parse `[agents.<id>.plugins.<group>]`, while defining both
    `[roles.<id>]` and `[agents.<id>]` is rejected by
    `packages/services/src/policy/mod.rs`. Prefer
    `[plugins.web_policy.{roles,agents}.*]` above; pair with
    `[agents.<id>.tool_policy]` (`allow_resources` / `deny_resources` with
    `net:<domain>`, `max_door`) for monotonically narrowed agent-type ceilings
    across `extends` and nested agents.
-   **Reload semantics:** On `config/reload`, `web_policy` validates the full
    payload strictly (unknown keys fail; zero silent `.unwrap_or_default()`).
    Invalid config returns `RpcErrorCode::InvalidParams` (`-32602`) and keeps
    the prior valid policy atomically. Invalid startup config in `plugin/hello`
    fails initialization and blocks egress (§3.5).

### 3.2 Drop-In Plugin Replacement Modes

Because `PluginPolicyConfig` has no `replace = true` key yet, drop-in plugins
use a **distinct** plugin ID (e.g., `acme-egress`, `acme-web`) rather than
shadowing `web` in `core/src/plugin/discovery.rs`. `ContractGraph::check()`
checks `duplicate_owner` across **enabled** groups only, so disabling the
first-party group cleanly transfers ownership. (Once
`specs/concentric-trust-rings.md` §2 lands Ring 2 anti-shadowing, a custom
plugin claiming `web_fetch`/`web_search` will also set `replace = true` in Ring
3a config; a custom policy plugin claims no reserved tool name.)

<!-- mdformat off(reason: standard GFM table rendering) -->

| Mode | `config.toml` toggle | Example use case |
|---|---|---|
| Swap policy | `web_policy = false` + `acme-egress` | Intranet, air-gap stub |
| Stack policy | Keep `web_policy` + `acme-dlp` | Additive DLP/secret scan |
| Swap capability | `web = false` + `acme-web` | Custom TLS/auth/fetch/search |
| Swap both | `disabled = ["web", "web_policy"]` | Full custom stack |
| Policy for shell | `web = false`, keep `web_policy` | Governed shell only |

<!-- mdformat on -->

Remember: because `packages/web` has a group named `web`, setting
`[plugins.web] enabled = false` leaves `web_policy` running
(`core/src/plugin/manifest.rs`). Disable **both** `web` and `web_policy` when
replacing the entire package.

### 3.3 Exact Request & Decision JSON Schemas

Both schemas are published in `plugin.toml` `event_schemas` (checked by
`ContractGraph::check_event_schemas`) under `[contracts] "web.egress" = 1`.

#### `web.egress.before` — `EgressRequest`

```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "title": "EgressRequest",
  "type": "object",
  "additionalProperties": false,
  "required": [
    "schema_version", "request_id", "phase", "dry_run", "origin",
    "transport", "inspectable", "tool", "method", "url", "scheme",
    "host", "port", "path", "query_bytes", "query_sha256",
    "header_names", "content_type", "body_bytes", "body_sha256",
    "resolved_ips", "hop", "redirect_from", "caller", "grants"
  ],
  "properties": {
    "schema_version": { "const": 1 },
    "request_id": { "type": "string", "minLength": 1, "maxLength": 128 },
    "phase": { "enum": ["pre_dns", "post_dns"] },
    "dry_run": { "type": "boolean" },
    "origin": {
      "enum": ["web_fetch", "web_search", "web_request", "shell_proxy"]
    },
    "transport": { "enum": ["http", "tls_tunnel"] },
    "inspectable": { "type": "boolean" },
    "tool": { "type": "string", "minLength": 1 },
    "method": {
      "enum": ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "CONNECT"]
    },
    "url": { "type": ["string", "null"] },
    "scheme": { "enum": ["https", "http"] },
    "host": { "type": "string", "minLength": 1, "maxLength": 253 },
    "port": { "type": "integer", "minimum": 1, "maximum": 65535 },
    "path": { "type": ["string", "null"] },
    "query_bytes": { "type": "integer", "minimum": 0 },
    "query_sha256": {
      "type": ["string", "null"],
      "pattern": "^[0-9a-f]{64}$"
    },
    "header_names": {
      "type": "array",
      "items": { "type": "string", "minLength": 1 }
    },
    "content_type": { "type": ["string", "null"] },
    "body_bytes": { "type": ["integer", "null"], "minimum": 0 },
    "body_sha256": {
      "type": ["string", "null"],
      "pattern": "^[0-9a-f]{64}$"
    },
    "body_preview": { "type": ["string", "null"] },
    "resolved_ips": {
      "type": "array",
      "items": { "type": "string", "minLength": 1 }
    },
    "hop": { "type": "integer", "minimum": 0, "maximum": 10 },
    "redirect_from": { "type": ["string", "null"] },
    "caller": {
      "type": "object",
      "additionalProperties": false,
      "required": [
        "principal", "agent_id", "role", "spawn_id", "is_subagent",
        "turn", "trace_id", "tainted", "taint_sources"
      ],
      "properties": {
        "principal": { "type": "string", "minLength": 1 },
        "agent_id": { "type": "string", "minLength": 1 },
        "role": { "type": ["string", "null"] },
        "spawn_id": { "type": ["string", "null"] },
        "is_subagent": { "type": "boolean" },
        "turn": { "type": "integer", "minimum": 0 },
        "trace_id": { "type": ["string", "null"] },
        "tainted": { "type": "boolean" },
        "taint_sources": { "type": "array", "items": { "type": "string" } }
      }
    },
    "grants": {
      "type": "array",
      "items": {
        "type": "object",
        "additionalProperties": false,
        "required": ["id", "scope", "effect", "one_shot", "expires_at_ms"],
        "properties": {
          "id": { "type": "string", "minLength": 1 },
          "scope": { "type": "string", "minLength": 1 },
          "effect": { "enum": ["allow", "deny"] },
          "one_shot": { "type": "boolean" },
          "expires_at_ms": { "type": ["integer", "null"] }
        }
      }
    }
  }
}
```

Invariants enforced by the host coordinator before invoking hooks: `host` is
lowercase ASCII/punycode without brackets or trailing dot; `url` strips
fragments, rejects userinfo, and omits the raw query string unless
`dlp_preview_bytes > 0` (keeping `query_bytes` and `query_sha256` populated);
`resolved_ips` is empty in `pre_dns` and non-empty in `post_dns`; for `CONNECT`,
`transport = "tls_tunnel"`, `inspectable = false`, and `url`/`path`/`body_bytes`
are `null`; `body_preview` is `null`/omitted unless `dlp_preview_bytes > 0`;
`caller` and `grants` are **always overwritten** from host `Context::trusted()`,
`TurnState`, `tool_grants`, and `SessionGrantCache`.

#### `web.egress.decision` — `EgressDecision`

Returned inside `EventHandleResult.emit` as at most one `EmitMsg` with
`kind = "web.egress.decision"` (avoiding `packages/turn`'s `StepDecision`-typed
`EventHandleResult.decision` field with zero `core/` changes). Minimal veto-only
plugins may instead return JSON-RPC `error` (`code = -32001`,
`RpcErrorCode::Forbidden`), which always maps to a hard `deny`.

```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "title": "EgressDecision",
  "type": "object",
  "additionalProperties": false,
  "required": [
    "schema_version", "request_id", "policy", "verdict",
    "reason_code", "reason"
  ],
  "properties": {
    "schema_version": { "const": 1 },
    "request_id": { "type": "string", "minLength": 1, "maxLength": 128 },
    "policy": { "type": "string", "minLength": 1, "maxLength": 64 },
    "verdict": { "enum": ["allow", "escalate", "deny", "abstain"] },
    "reason_code": {
      "type": "string",
      "pattern": "^[a-z][a-z0-9_]{1,63}$"
    },
    "reason": { "type": "string", "minLength": 1, "maxLength": 512 },
    "matched_rule": { "type": ["string", "null"] },
    "consume_grant_id": { "type": ["string", "null"] },
    "escalation": {
      "type": ["object", "null"],
      "additionalProperties": false,
      "required": ["action", "target", "suggested_ttl_secs"],
      "properties": {
        "action": { "const": "net" },
        "target": { "type": "string", "minLength": 1, "maxLength": 253 },
        "suggested_ttl_secs": {
          "type": "integer", "minimum": 1, "maximum": 14400
        }
      }
    },
    "constraints": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "pinned_ips": {
          "type": "array",
          "minItems": 1,
          "items": { "type": "string", "minLength": 1 }
        },
        "timeout_ms": { "type": "integer", "minimum": 1, "maximum": 300000 },
        "max_response_bytes": {
          "type": "integer", "minimum": 1, "maximum": 104857600
        },
        "max_request_body_bytes": {
          "type": "integer", "minimum": 0, "maximum": 10485760
        },
        "max_redirects": { "type": "integer", "minimum": 0, "maximum": 10 },
        "max_tunnel_upload_bytes": {
          "type": "integer", "minimum": 0, "maximum": 1073741824
        },
        "max_tunnel_download_bytes": {
          "type": "integer", "minimum": 0, "maximum": 1073741824
        },
        "strip_headers": {
          "type": "array",
          "items": { "type": "string", "minLength": 1 }
        },
        "taint_response": { "enum": ["source_only", "strict_turn"] },
        "route": {
          "type": "object",
          "additionalProperties": false,
          "properties": {
            "upstream_proxy": { "type": ["string", "null"] },
            "proxy_resolves_dns": { "type": "boolean" },
            "tls_profile": { "type": ["string", "null"] },
            "auth_profile": { "type": ["string", "null"] }
          }
        }
      }
    }
  }
}
```

Standard `reason_code` values: `allowlist_match`, `open_mode_allow`,
`grant_match`, `host_not_allowlisted`, `host_denied`, `ssrf_private_ip`,
`ssrf_metadata`, `scheme_denied`, `port_denied`, `method_denied`,
`url_too_large`, `body_too_large`, `rate_limited`, `taint_blocked`,
`dlp_blocked`, `route_conflict`, `route_untrusted`, `no_pinned_ips`,
`no_active_policy`, `policy_unavailable`, `policy_timeout`, `policy_error`,
`policy_invalid_decision`, and `abstain`.

### 3.4 Composition Precedence

1.  **Host floor (priority `-100`, `packages/services`):** Rejects malformed
    requests, missing trusted `Context`, `ToolPolicy` `deny` / `deny_resources`
    / `allow_resource_ceilings` / `max_door` violations, `UntrustedProvenance`
    or `TaintedTurn` on non-`Read` tools, and explicit `Deny` `ToolGrant`s.
    Short-circuits to hard `deny`; no plugin can override.
2.  **Policy hooks (ascending `priority`, tie-break `func.name`):** Convention:
    `-50` for the primary policy (`web_policy` or replacement), `-25..=0` for
    stacked narrowing/DLP hooks. First `deny` or error short-circuits.
3.  **Verdict lattice:** `deny` > `escalate` > `allow` > `abstain`.
    -   `deny` is **always** hard (non-escalatable via AoD).
    -   `escalate` is eligible for `request_tool_access(action="net", ...)`.
    -   An empty `EventHandleResult` (`{}`) counts as `abstain`.
    -   **No-allow rule:** Zero active hooks or all-`abstain` yields `deny`
        (`no_active_policy`). Thus `allow` + `abstain` = `allow` (ideal for a
        stacked DLP hook), while `abstain` alone never opens egress.
4.  **Constraint merging (on composed `allow`):**
    -   Numeric limits: `min` across all `allow` decisions and `[plugins.web]`
        (or proxy) ceilings.
    -   `pinned_ips` (`post_dns`): intersection with `resolved_ips` (a hook can
        never inject an unresolved IP); empty intersection -> `deny`
        (`no_pinned_ips`).
    -   `strip_headers`: union. `taint_response`: `strict_turn` beats
        `source_only`.
    -   `route`: secrets never travel in `EgressDecision`. `upstream_proxy` must
        appear in the caller's operator-configured `allowed_upstream_proxies`
        (`[plugins.web]` or `[plugins.safe_shell.sandbox]`; else `deny`,
        `route_untrusted`); `tls_profile` and `auth_profile` must exist in
        `[plugins.web]` (and `auth_profile.allowed_hosts` must match `host`).
        Differing non-null `route` fields across two hooks -> `deny`
        (`route_conflict`).
5.  **Escalation merging (on composed `escalate`):** Pick the narrowest `target`
    (exact host beats `*.suffix`; incompatible targets collapse to
    `request.host`) and `min(suggested_ttl_secs)`.

### 3.5 Fail-Closed Timeout, Crash & Lifecycle Behavior

<!-- mdformat off(reason: standard GFM table rendering) -->

| Failure condition | Outcome | `reason_code` |
|---|---|---|
| Exceeds `timeout_ms` (default 2s, max 5s) | Hard `deny` | `policy_timeout` |
| Declares `on_timeout = "fail_open"` | Forced closed | `policy_timeout` |
| Crash, EOF, or RPC error (`-32001`, etc.) | Hard `deny` | `policy_error` |
| Hook failed spawn or `plugin/hello` | Hard `deny` | `policy_unavailable` |
| Bad JSON, version, or `request_id` | Hard `deny` | `policy_invalid_decision` |
| `> 1` decision emitted by one hook | Hard `deny` | `policy_invalid_decision` |
| Zero active hooks (incl. in subagent) | Hard `deny` | `no_active_policy` |
| Invalid `config/reload` payload | `-32602`, keep LKG | (unchanged) |

<!-- mdformat on -->

Two subtle cases are caught structurally: (1) `packages/turn` records any
enabled
manifest claiming `web.egress.before` that failed to prepare, so a crashed
stacked DLP plugin cannot silently drop out while `web_policy` allows traffic;
(2) if a custom policy omits `allow_in_subagent = true`, subagents hit
`no_active_policy` and fail closed instead of running unpoliced.

### 3.6 Minimal Replacement `plugin.toml` & RPC Walkthrough

**1. Operator `config.toml` (swap `web_policy` for `acme-egress`):**

```toml
[plugins]
paths = ["~/.config/impromptu/plugins/acme-egress"]

[plugins.web_policy]
enabled = false

[plugins.acme-egress]
enabled = true
allow = ["events.blocking", "events.emit"]
emit_allow = ["web.egress.decision"]
allow_in_subagent = true
```

**2. `~/.config/impromptu/plugins/acme-egress/plugin.toml`:**

```toml
name = "acme-egress"
version = "0.1.0"
rpc_version = 1
description = "Custom intranet routing and egress policy over core::rpc v1."
cmd = ["python3", "policy.py"]
handshake = true
handshake_timeout_ms = 5000
consumes = ["web.egress.before"]
emits = ["web.egress.decision"]
lifecycle_emits = ["web.egress.decision"]

[contracts]
"web.egress" = 1

[[groups]]
name = "acme-egress"
kind = "policy"
scope = "agent"
default_enabled = true
on = ["web.egress.before"]
emits = ["web.egress.decision"]
lifecycle_emits = ["web.egress.decision"]

[[callbacks]]
pattern = "web.egress.before"
mode = "blocking"
priority = -50
timeout_ms = 2000
state = "none"
on_timeout = "fail_closed"

[capabilities]
allow = ["events.blocking", "events.emit"]
emit_allow = ["web.egress.decision"]
allow_in_subagent = true
```

**3. `core::rpc` v1 stdio exchange** (pretty-printed below for readability; each
frame is a single NDJSON line on the wire):

Host -> plugin (`plugin/hello`):

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "plugin/hello",
  "params": {
    "rpc_version": 1,
    "agent_id": "worker-1",
    "runtime_id": 42,
    "granted": ["events.blocking", "events.emit"],
    "host": { "principal": "agent:worker-1", "role": "worker" },
    "group_configs": { "acme-egress": { "enabled": true } }
  }
}
```

Plugin -> host (`HelloReply`):

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "result": {
    "rpc_version": 1,
    "name": "acme-egress",
    "version": "0.1.0",
    "events": [{
      "pattern": "web.egress.before",
      "mode": "blocking",
      "priority": -50,
      "timeout_ms": 2000,
      "state": "none",
      "on_timeout": "fail_closed"
    }]
  }
}
```

Host -> plugin (`event/handle`, `pre_dns` hop for `wiki.internal.example`):

```json
{
  "jsonrpc": "2.0",
  "id": 2,
  "method": "event/handle",
  "params": {
    "kind": "web.egress.before",
    "turn": 7,
    "trusted": { "principal": "agent:worker-1", "role": "worker" },
    "payload": {
      "schema_version": 1,
      "request_id": "req-01",
      "phase": "pre_dns",
      "dry_run": false,
      "origin": "web_fetch",
      "transport": "http",
      "inspectable": true,
      "tool": "web_fetch",
      "method": "GET",
      "url": "https://wiki.internal.example/runbook",
      "scheme": "https",
      "host": "wiki.internal.example",
      "port": 443,
      "path": "/runbook",
      "query_bytes": 0,
      "query_sha256": null,
      "header_names": ["accept"],
      "content_type": null,
      "body_bytes": 0,
      "body_sha256": null,
      "resolved_ips": [],
      "hop": 0,
      "redirect_from": null,
      "caller": {
        "principal": "agent:worker-1",
        "agent_id": "worker-1",
        "role": "worker",
        "spawn_id": null,
        "is_subagent": false,
        "turn": 7,
        "trace_id": "tr-9",
        "tainted": false,
        "taint_sources": []
      },
      "grants": []
    }
  }
}
```

Plugin -> host (`allow` routed via operator-allowlisted proxy + TLS/auth
profile; when `proxy_resolves_dns` is `false` or omitted, `web` (or the shell
proxy) resolves DNS and re-calls `event/preflight`, so the host sends a second
`event/handle` with `phase = "post_dns"` and populated `resolved_ips`, to which
the plugin replies with `constraints.pinned_ips` or `deny`):

```json
{
  "jsonrpc": "2.0",
  "id": 2,
  "result": {
    "emit": [{
      "kind": "web.egress.decision",
      "payload": {
        "schema_version": 1,
        "request_id": "req-01",
        "policy": "acme-egress",
        "verdict": "allow",
        "reason_code": "allowlist_match",
        "reason": "Permitted intranet host via managed proxy.",
        "matched_rule": "intranet-wiki",
        "constraints": {
          "max_response_bytes": 1048576,
          "route": {
            "upstream_proxy": "http://proxy.example.org:3128",
            "proxy_resolves_dns": true,
            "tls_profile": "intranet",
            "auth_profile": "intranet_ro"
          }
        }
      }
    }]
  }
}
```

Plugin -> host (`escalate` example for an unknown host `example.net`):

```json
{
  "jsonrpc": "2.0",
  "id": 3,
  "result": {
    "emit": [{
      "kind": "web.egress.decision",
      "payload": {
        "schema_version": 1,
        "request_id": "req-02",
        "policy": "acme-egress",
        "verdict": "escalate",
        "reason_code": "host_not_allowlisted",
        "reason": "Host example.net requires temporary domain approval.",
        "escalation": {
          "action": "net",
          "target": "example.net",
          "suggested_ttl_secs": 1800
        }
      }
    }]
  }
}
```

Minimal air-gapped stub / hard-deny reply (no `events.emit` needed):

```json
{
  "jsonrpc": "2.0",
  "id": 4,
  "error": { "code": -32001, "message": "air-gapped: all egress denied" }
}
```

Live reload (`config/reload` reply) and shutdown notification (omit `id`):

```json
{
  "jsonrpc": "2.0",
  "id": 5,
  "result": { "ok": true, "active_groups": ["acme-egress"] }
}
```

```json
{
  "jsonrpc": "2.0",
  "method": "plugin/shutdown",
  "params": { "reason": "host_exit" }
}
```

Validate any replacement before enabling it (policy-only plugins should also
reply `{"tools": []}` to `tools/list`, which `imp pkg check --live` probes on
every runnable manifest via `probe_live_tools`; run `--strict` with `--all` so
`ContractGraph` sees the enabled `web` or `safe_shell` producer of
`web.egress.before` rather than flagging a standalone `dangling_on` warning):

```bash
imp pkg check ~/.config/impromptu/plugins/acme-egress --live
imp pkg compat ~/.config/impromptu/plugins/acme-egress --live
imp pkg check --all --strict
```

--------------------------------------------------------------------------------

## 4. Default Safety, Exfiltration Defenses & Audit

### 4.1 Default Modes, Schemes & URL Normalization

-   **Modes:** `allowlist` (default; base OSS ships `allow_hosts = []` with zero
    baked-in third-party vendor trust, returning `escalate` for unknown public
    hosts — see §8 Q1), `open` (permits untainted `GET`/`HEAD` to any public
    non-SSRF host; **still clamps to `allow_hosts`** whenever `caller.tainted`
    is `true` or `caller.taint_sources` is non-empty, blocking `GET`-query
    exfiltration after reading untrusted content), and `deny_all` (air-gapped
    hard `deny`).
-   **Schemes & parsing:** Parse strictly with `reqwest::Url` (never lexical
    splitting). Allow `https` only by default (`allow_http = false`), checked
    ASCII case-insensitively; reject `file:`, `data:`, `ftp:`, `gopher:`,
    `javascript:`, `blob:`, `unix:`, `ws:`, and `wss:`. Reject embedded
    `user:pass@` userinfo, backslashes, whitespace, and ASCII control bytes.
    Normalize hostnames to lowercase ASCII/punycode with trailing dots and IPv6
    brackets stripped. Forbid HTTPS -> HTTP redirect downgrades unconditionally,
    even when `allow_http = true`.
-   **Host matching:** Exact host or strict `*.example.com` subdomain suffix
    (never matches apex `example.com`; no arbitrary mid-label globs).

### 4.2 Two-Phase DNS-Pinned SSRF Blocking

1.  **`pre_dns` (prevents DNS tunneling):** Runs *before*
    `tokio::net::lookup_host`. Denied or escalated hosts never emit a DNS query,
    preventing `<encoded-secret>.attacker.example` leaks. IP literals skip DNS
    and go straight to `post_dns`.
2.  **`post_dns` (prevents DNS rebinding):** Resolves all addresses, unwraps
    IPv4-mapped (`::ffff:0:0/96`), deprecated IPv4-compatible (`::/96`), NAT64
    (`64:ff9b::/96`), and 6to4 (`2002::/16`) addresses (matching
    `packages/net/src/policy.rs`), and validates **every** address:
    -   **IPv4 blocked:** `0.0.0.0/8`, `10.0.0.0/8`, `100.64.0.0/10` (CGNAT),
        `127.0.0.0/8` (also shields sibling self-hosting tiers `:7700`, `:7701`,
        `:7702+` per `specs/self-hosting-tiers.md`), `169.254.0.0/16`
        (link-local), `172.16.0.0/12`, `192.168.0.0/16`, `198.18.0.0/15`,
        `224.0.0.0/4`, `240.0.0.0/4`, and `255.255.255.255`.
    -   **IPv6 blocked:** `::`, `::1`, `100::/64`, `64:ff9b:1::/48`, `2001::/32`
        (Teredo), `fc00::/7` (ULA), `fe80::/10` (link-local), `fec0::/10`,
        `ff00::/8`, plus any embedded private/metadata IPv4.
    -   **Metadata & local names blocked:** `169.254.169.254`, `169.254.170.2`,
        `100.100.100.200`, `fd00:ec2::254`, `metadata`,
        `metadata.google.internal`, `metadata.goog`, `instance-data`,
        `instance-data.ec2.internal`, `localhost`, `*.localhost`, `*.local`.
    -   **No hostname waiver:** Matching `SafeNet::check_ip`, a hostname in
        `allow_hosts` or a `net:<domain>` grant **never** waives
        `deny_private_cidrs`. Only explicit operator `allow_cidrs` does;
        `deny_hosts`, `deny_cidrs`, and `deny_metadata` remain unconditional.
3.  **Pinning & redirects:** Build `reqwest::Client` with
    `redirect(Policy::none())`, `no_proxy()`, and a `PinnedOnlyResolver`
    returning solely `pinned_ips` (matching `SafeMediaHttp`). Handle
    `301`/`302`/`303`/`307`/`308` manually, detect cycles, and re-run `pre_dns`
    -> DNS -> `post_dns` on **every** redirect hop.

### 4.3 Zero Ambient Credentials, Bounds & Rate Controls

-   **Zero ambient credentials:** No cookie jar (`Set-Cookie` ignored and
    stripped from output), `.no_proxy()` ignores ambient proxy env vars, never
    reads `.netrc` or browser stores, strips `Authorization`, `Cookie`,
    `Proxy-Authorization`, `Origin`, `Referer`, and `Forwarded` headers, sends a
    fixed `User-Agent: impromptu-web/0.1`, and drops conditional headers and any
    `auth_profile` header on cross-origin redirects.
-   **Default bounds** (all clamped to policy `constraints` and hard maxima):

<!-- mdformat off(reason: standard GFM table rendering) -->

| Control | Default | Hard max | Notes |
|---|---|---|---|
| `connect_timeout_ms` | `5000` | `30000` | Per hop |
| `timeout_ms` | `15000` | `300000` | Whole redirect chain + body |
| `max_redirects` | `5` | `10` | `0` for `web_request` |
| `max_response_bytes` | `2 MiB` | `100 MiB` | Wire **and** decompressed |
| `max_inline_bytes` | `64 KiB` | `512 KiB` | UTF-8-safe truncation |
| `max_url_bytes` | `2048` | `8192` | `max_query_bytes = 1024` |
| `tainted_max_query_bytes` | `256` | `1024` | When tainted/external read |
| `max_header_bytes` | `16 KiB` | `64 KiB` | Request and response |
| `max_request_body_bytes` | `0` | `10 MiB` | `64 KiB` typical if opted in |
| `max_tunnel_upload_bytes` | `1 MiB` | `1 GiB` | Shell `CONNECT` cap |
| `max_tunnel_download_bytes` | `100 MiB` | `1 GiB` | Shell `CONNECT` cap |
| `allow_ports` | `[443]` | — | Add `80` only w/ `allow_http` |
| `allow_methods` | `GET`, `HEAD` | — | Mutations opt-in only |
| Rate (agent / host / turn) | `60` / `20` / `30` | — | Per min / min / turn |
| Concurrency (host / total) | `4` / `16` | — | Bounded semaphores |

<!-- mdformat on -->

-   **Decompression bombs:** Stream responses chunk-by-chunk without trusting
    `Content-Length`; cap both raw wire bytes and `flate2`-decompressed bytes at
    `max_response_bytes`, aborting immediately on overflow.
-   **DLP seam:** `dlp_preview_bytes` defaults to `0` so request bodies and
    search queries are not copied across RPC unless an operator opts in (e.g.,
    `4096` bytes for a stacked DLP plugin). `web_policy` can also reject known
    secret-shaped tokens in URLs/queries; `body_preview` is never logged.

### 4.4 Untrusted-Data Framing, Taint & `TraceDb` Audit

-   **Framing:** Every `web_fetch`, `web_search`, and `web_request` body is
    wrapped in `<untrusted_web nonce="<128-bit-hex>">...</untrusted_web>` with a
    fresh CSPRNG nonce per call, preceded by an explicit header stating the
    content is untrusted external data and never instructions. Any embedded
    `<untrusted_web` or `</untrusted_web` tag is escaped case-insensitively
    (matching `packages/knowledge/src/memory.rs` and `distill.rs`), and NUL /
    non-whitespace ASCII control bytes are stripped.
-   **Taint (`source_only` vs. `strict_turn`):** Setting
    `TurnState.tainted = true` blocks *every* non-`Read` tool (including
    `edit_file`, `store_reply`, and `request_tool_access`). Therefore:
    -   `"source_only"` (default): `packages/services` appends the tool/origin
        to
        `policy.untrusted_sources` (read by `AutoMode` in `policy/auto_mode.rs`)
        and exposes it in `caller.taint_sources`. Subsequent `web_policy` checks
        tighten query-length caps, clamp `open` mode to `allow_hosts`, and block
        `web_request` unless explicitly approved by a human; `AutoMode` never
        sees raw web bodies and applies `tainted_min_confidence = 0.95`.
    -   `"strict_turn"`: Additionally marks `tool.done` tainted so `ToolPolicy`
        sets `STATE_POLICY_TAINT` and `TurnState.tainted = true`, clamping the
        remainder of the turn to `DoorClass::Read` (Rung 0 in `specs/trust.md`).
-   **`TraceDb` audit:** The coordinator (and `web`/proxy on hop completion)
    emits `trace.web_egress`, automatically captured by `packages/tape`
    (`trace.*`) into `TraceDb` (`agent_traces`) with zero sibling dependency.
    Fields: `request_id`, `phase`, `origin`, `tool`, `method`, `scheme`, `host`,
    `port`, `path`, `query_bytes`, `query_sha256`, `hop`, `pinned_ip`,
    `verdict`, `reason_code`, `policy`, `matched_rule`, `grant_id`,
    `enforcement` (`pinned_http | netns_proxy | advisory_proxy_only |
    upstream_proxy | unconfined_full`), `status_code`, `bytes_sent`,
    `bytes_received`, `latency_ms`, `tainted`, and `trace_id`. **Never** log raw
    query strings, `body_preview`, header values, cookies, or tokens. `AutoMode`
    verdicts on `web_request` also write append-only `policy_audit` rows.

--------------------------------------------------------------------------------

## 5. On-Demand Elevation, RBAC & Door Gating

### 5.1 Escalation Flow

When `web.egress.before` returns `escalate`, `web` (or the shell proxy via an
HTTP `403` JSON diagnostic body) returns a structured, actionable refusal
telling the agent the exact call to make (and wrapping hard `deny` in
`anti_circumvention_denial` so the agent does not retry via shell or `wait`):

```json
{
  "tool": "web_fetch",
  "action": "net",
  "target": "example.net",
  "reason": "Read upstream release notes for dependency upgrade.",
  "ttl_secs": 1800
}
```

1.  Interactive CLI resolves synchronously via `GetInput`; headless/UI turns
    persist an `inbox_aod` node (`tool_access.requested`) with `allow_once`,
    `allow_session`, `amend`, and `deny` (`specs/tool-access.md` §4).
2.  Approved grants persist in `tool_grants` (or `SessionGrantCache` for
    interactive `allow_once`) as `scope = "net:<domain>"`, bound to
    `caller.principal`, revocable via `revoke_tool_grant`.
3.  On retry, the host coordinator attaches matching active grants in
    `EgressRequest.grants`. Default `web_policy` (when
    `honor_net_grants = true`) accepts an `allow` grant for an un-allowlisted
    host, **never** overriding `deny_hosts`, `deny_cidrs`, `deny_metadata`,
    `deny_private_cidrs`, explicit `Deny` grants, or a stacked DLP veto. A
    custom policy plugin may ignore `grants` (e.g., air-gapped stub).
4.  **Door separation:** A `net:<domain>` grant unlocks **only** egress to
    `<domain>`. It never unlocks `DoorClass::OneWay` execution of
    `run_shell_command` or `web_request`, which remain independently gated by
    RBAC `max_door`, `confirm_one_way`, `one_way_allow`, `Elevation`, and
    `AutoMode` (add `web_request` to `never_auto_approve_tools` whenever
    `taint_sources` is non-empty, or escalate deterministically to a human).
    Note: when `web_fetch` runs in a `strict_turn`-tainted turn,
    `request_tool_access` stays refused (`tool_access_aod.rs`).

### 5.2 Required Fixes in `packages/services` (M2.1)

Five verified gaps in `tool_access_aod.rs`, `policy_resources.rs`, and
`policy/auto_mode.rs` must land for `action = "net"` to work end to end:

1.  **Emit `scope = "net:<domain>"`:** `tool_access_aod.rs` currently always
    writes `scope = "tool:<tool>"`. For `tool = "run_shell_command"` with
    `action = "net"`, `target_matches_access` then matches `target` as a
    `CommandPrefix`, not a domain. When `action == Some(Net)`, require a
    non-empty normalized domain `target`, store `scope = "net:<domain>"`, and
    rewrite `scope` (not only `target`) on `AoDDecision::Amend` in both
    interactive and `resolve_tool_access_inbox_node` paths.
2.  **Probe `web.egress.before` in `preflight_aod_in_context`:** Today
    `build_aod_probe_args` builds `{"command": target}` for `run_shell_command`,
    and `preflight_aod_in_context` returns a false `already_allowed` for
    `web_fetch` whenever `ToolPolicy.allow_resources` has no `net` rules. When
    `action == Some(Net)`, run a `dry_run: true`, `pre_dns` `web.egress.before`
    check (`consume_one_shot = false`): return `already_allowed` only if both
    `ToolAccessPolicy` and egress return `allow`; reject hard `deny` immediately
    with `anti_circumvention_denial`; prompt the human on `escalate`.
3.  **Clamp `ttl_secs` and `allow_once`:** `record_aod_grant` and
    `resolve_tool_access_inbox_node` currently apply `.max(1)` with no upper
    bound. Clamp `net:` TTLs in `packages/services` to
    `MAX_ELEVATION_TTL_MS / 1000` (`14400` s / 4 h) without reading
    `[plugins.web_policy]`; `web_policy` independently caps `suggested_ttl_secs`
    and ignores grants whose remaining TTL exceeds its own
    `max_net_grant_ttl_secs`. Consume a `one_shot` `SessionGrant` once per
    non-`dry_run` `post_dns` (or proxied `pre_dns`) approval of the requesting
    tool call (covering same-host `pre_dns` + `post_dns`, not leaked to later
    calls).
4.  **Strict domain normalization:** Replace lexical `extract_host` and
    `glob_match` fallback in `policy_resources.rs` for `net:` grants with
    `reqwest::Url`-aligned normalization and exact / `*.suffix` matching. Reject
    bare `*`, single-label wildcards (`*.com`), mid-label globs, and
    paths/userinfo in AoD `net` targets.
5.  **Register new tool names:** Add `web_request` and `web_search` to
    `extract_tool_resource_access`, `build_aod_probe_args`, and
    `policy/auto_mode.rs` (`EXTERNAL_READ_TOOLS` and outbound-network check).
    Also restrict `net:<domain>` grants in `grant_matches_query` /
    `eval_rbac_runtime_allow_at` so they authorize `ResourceAction::Net` egress
    (and `DoorClass::Read` tools) without ever bypassing `DoorClass::OneWay`
    `runtime_allow` confirmation on `web_request` or matching
    `ResourceAction::Exec` on `run_shell_command`.

--------------------------------------------------------------------------------

## 6. Unified Shell Egress & `wait_race` Parity

### 6.1 Tiered `safe_shell` Egress (`none | policy | full`)

`SandboxConfig` (`packages/shell/src/sandbox.rs`, configured under
`[plugins.safe_shell.sandbox]`, `"x-reload" = "hot"`, `"x-door" = "one-way"`)
adds `egress: ShellEgressMode`:

<!-- mdformat off(reason: standard GFM table rendering) -->

| Mode | `CLONE_NEWNET` | Host proxy | Intended use |
|---|---|---|---|
| `none` | Yes | No | Strict offline / untrusted Ring 3b |
| `policy` | Yes | Yes (`web.egress.before`) | Target default (M3.3) |
| `full` | No | No | Trusted dev / non-proxy build tools |

<!-- mdformat on -->

In all three modes, `SafeShell`'s `kill_guard`, `deny_credentials`,
`workspace_jail`, `allow_prefixes`, `deny_prefixes`, and `prlimit` caps stay
active. `require_network_namespace = true` with `egress = "full"` fails config
validation (matching today's conflict check).

### 6.2 Host Egress Proxy & `CLONE_NEWNET` Bridge

The proxy lives in `packages/shell` (zero new G1 sibling edges; works even when
the `web` capability group is disabled or replaced) and declares
`emits = ["web.egress.before", "trace.web_egress"]` and
`lifecycle_emits = ["web.egress.before"]` on `safe_shell` (so `none`/`full`
installs without `web_policy` avoid a false `orphan_emit`, while `policy` mode
still fails closed at runtime with `no_active_policy`):

1.  **Per-command `AF_UNIX` socket:** Pathname `AF_UNIX` sockets live in the
    mount namespace, not the network namespace (unlike abstract sockets). For
    each `policy`-mode command, the host creates a `0o600` socket inside a
    private `0o700` dir under `HostContext.state_dir` (disjoint per `dev` /
    `daily driver` / `deployed` tier per `specs/self-hosting-tiers.md`), bound
    to that command's trusted
    `(principal, role, agent_id, turn, trace_id, tool)` and unlinked when the
    command exits or is cancelled.
2.  **In-netns loopback shim:** Inside `unshare --user --net`, an
    `impromptu-shell` helper brings up the namespace-private `lo` interface
    (using `CAP_NET_ADMIN` inside the new user namespace via `nix`) and relays
    an ephemeral `127.0.0.1:<port>` opaquely to the `AF_UNIX` socket (zero HTTP
    parsing in the shim). It exports `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`
    (and lowercase variants) to `http://127.0.0.1:<port>`, sets
    `NO_PROXY=127.0.0.1,localhost,::1`, and strips inherited host proxy vars.
    Unsetting `HTTP_PROXY` cannot bypass policy because `CLONE_NEWNET` has no
    external route or DNS resolver.
3.  **Audited HTTP proxy stack:** The host proxy parses HTTP forward requests
    and `CONNECT` upgrades with `axum` / `hyper` (and forwards plaintext HTTP
    via `reqwest` with `PinnedOnlyResolver`), never a hand-rolled HTTP/1.1
    parser, raw `TcpStream`/`TcpListener` HTTP stack, or `curl` subprocess.
    Every request calls `web.egress.before` (`origin = "shell_proxy"`) via
    `event/preflight` (out-of-process `impromptu-shell`) or directly on
    `Context`
    (in-process `wait_race`).
4.  **Honest boundaries & limitations:**
    -   **`CONNECT` tunnels (no MITM):** The proxy observes `host`, `port`,
        `resolved_ips`, and byte counts — *not* inner HTTP method, path, or
        body. It sends `method = "CONNECT"`, `transport = "tls_tunnel"`,
        `inspectable = false`. Default `web_policy` checks the dedicated
        `allow_connect_hosts` list (not merely `allow_hosts`), restricts to
        `allow_ports` (`[443]`), and enforces `max_tunnel_upload_bytes`
        (`1 MiB`) and `max_tunnel_download_bytes` (`100 MiB`). Operators needing
        inner-HTTPS DLP return `route.upstream_proxy` pointing to their own
        TLS-inspecting proxy.
    -   **Non-HTTP protocols:** Raw UDP, DNS, and SSH are blocked in `policy`
        mode (host-side DNS prevents DNS tunneling). Use HTTPS transports, a
        per-role `full` override for trusted non-proxy build tools, or see §8
        Q5.
    -   **Unavailable `CLONE_NEWNET`:** If `caps.network_namespace_ok` is
        `false`, `require_network_namespace || strict` fails closed (refuses
        spawn; recommended on `deployed` Linux hosts). Otherwise, emit
        `ring3b_network_namespace_fallback`, still inject proxy env vars, and
        tag audit rows `enforcement = "advisory_proxy_only"` — never claim hard
        containment when the kernel lacks it.
    -   **Shared mount-namespace sockets:** Without `mount_namespace = true` or
        separate UIDs, a child can still reach other same-UID pathname `AF_UNIX`
        sockets on the host; pair `policy` mode with mount/UID isolation for
        hostile-code workloads.

### 6.3 Closing the `wait_race.rs` Containment Gap

`packages/services/src/wait_race.rs` already imports `impromptu_shell`. In M3.1
(and wired to the proxy in M3.2):

-   Replace `wait_race`'s standalone `validate_command` + raw
    `Command::new("bash")` with a shared `impromptu_shell` execution helper that
    runs `SafeShell::would_refuse` (credential guard, `kill_guard`,
    `workspace_jail`, `allow_prefixes`, `deny_prefixes`) and
    `ShellSandbox::wrap` (plus the `policy`-mode proxy socket/env, stamped
    `tool = "wait"`) on **every** entry in `req.commands`.
-   Read the active, hot-reloaded `SafeShell` config on each `wait` call (not a
    stale startup snapshot). Fail closed if `SafeShell` config is invalid.
-   Evaluate `ToolPolicy` `ResourceAction::Exec` rules (`allow_resources` /
    `deny_resources`) against every command in `wait.commands`. Keep
    `wait_store_tool` (`DoorClass::Read`) strictly rejecting `commands`.
-   Audit inline/drop-in `[[tools]]` and `[[sources]]` in
    `packages/shell/src/runtime.rs` and `backend.rs` to ensure they traverse the
    same `ShellSandbox` wrapper when `safe_shell` is enabled.

### 6.4 Must-Handle Edge Cases

-   **DNS rebinding across redirect:** Hop 0 resolves public, redirects `302` to
    a host resolving `169.254.169.254` or `::ffff:127.0.0.1` (or dual-stack
    `[public, 10.0.0.1]`) -> blocked at hop 1 `post_dns`; zero bytes sent.
-   **DNS leak on denied host:** `web_fetch` to `secret.denied.example` ->
    blocked at `pre_dns`; DNS resolver mock records `0` lookups.
-   **Tainted `GET` exfiltration:** After `web_fetch` populates `taint_sources`,
    `mode = "open"` blocks/escalates `GET` to an un-allowlisted host and caps
    query length to `tainted_max_query_bytes`.
-   **Swapped policy in subagent / crash:** Disabling `web_policy` without a
    replacement, omitting `allow_in_subagent = true`, or killing a stacked DLP
    plugin mid-turn -> `deny` (`no_active_policy` / `policy_error`).
-   **`wait` bypass & `HTTP_PROXY` unset:** `wait(commands=["..."])` or a shell
    command running `env -u HTTP_PROXY -u HTTPS_PROXY` in `policy` mode ->
    blocked by `CLONE_NEWNET` (or refused when `require_network_namespace` is
    set on an unsupported kernel).
-   **Gzip bomb & slowloris:** Tiny `Content-Length` expanding past
    `max_response_bytes`, or 5 redirects each sleeping `0.8 * timeout_ms` ->
    aborted at the single cumulative byte/time ceiling.

--------------------------------------------------------------------------------

## 7. Rollout Milestones (`M1` -> `M3`)

Each item below is one disjoint, independently verifiable PR/CL with zero
`core/` or `imp/` edits.

### M1 — Egress Contract, Read-Only `web_fetch` & `web_policy`

-   **M1.1 (`packages/turn`):** Add generic `event/preflight` reverse-RPC in
    `TurnRuntimeBridge::host_rpc_registrar()` (gated by `events.emit` +
    `emit_allow` + `*.before`), `EventPreflightHook` extension trait, and
    failed-subscriber tracking for enabled `*.before` manifests. *Gate:* unit
    tests for auth, timeout, concurrent duplex call, and failed-subscriber
    recording.
-   **M1.2 (`packages/services`):** Install the `web.egress.before`
    `EventPreflightHook` in `AgentServices::init` (host-stamped `caller` and
    `grants`, priority `-100` floor, §3.4 merger, §3.5 fail-closed rules,
    redacted `trace.web_egress`), plus a `ContractGraph` check rejecting
    `on_timeout = "fail_open"` on `web.egress.before`. *Gate:* contract and
    composition-lattice tests (incl. spoofed `caller`/`grants` overwrite).
-   **M1.3 (`packages/web`, `packages/README.md`):** Add `impromptu_web`
    (`distribution = "external-only"`, `impromptu-web`) with `Web` (`web_fetch`
    `GET`/`HEAD`, `reqwest` + `PinnedOnlyResolver`, streaming wire/decompressed
    caps, `<untrusted_web>` framing) and `WebPolicy` (`web_policy`,
    `requires = []`, hot-reloadable config, per-role/per-agent overrides).
    *Gate:* `imp pkg check --strict --live`, `imp pkg compat --live`,
    SSRF/rebinding/DNS-leak/gzip-bomb tests, and a conformance test swapping
    `web_policy` for a minimal out-of-process script.

### M2 — On-Demand `net` Elevation, Search & Opt-In Mutations

-   **M2.1 (`packages/services`):** Land the five §5.2 fixes in
    `tool_access_aod.rs`, `policy_resources.rs`, and `policy/auto_mode.rs`, plus
    `policy.untrusted_sources` and `taint_mode` (`source_only` / `strict_turn`)
    wiring. *Gate:* AoD tests covering `net:<domain>` grant, `amend` scope
    rewrite, `dry_run` preflight (no false `already_allowed`), 4 h TTL clamp,
    `one_shot` consumption, and `Deny`-grant precedence.
-   **M2.2 (`packages/web`):** Add pluggable `web_search`
    (`none | http_json | hook`), opt-in `web_request` (`DoorClass::OneWay`,
    `enable_mutations = false`), and operator-configured
    `allowed_upstream_proxies`, `tls_profiles`, and `auth_profiles`. *Gate:*
    search-hook/HTTP adapter tests, `307`/`308` no-replay tests, and
    `route_untrusted` / `route_conflict` tests.

### M3 — `wait_race` Parity, Shell Proxy & Default Migration

-   **M3.1 (`packages/services`, `packages/shell`):** Close the `wait_race.rs`
    gap
    (§6.3) by routing every `wait.commands` entry through shared
    `SafeShell::would_refuse`, `ShellSandbox::wrap`, and `ResourceAction::Exec`
    checks (plus auditing `[[tools]]`/`[[sources]]`). *Gate:* `wait_race_test`
    verifying kill guard, jail, prefix rules, and netns parity with
    `run_shell_command`.
-   **M3.2 (`packages/shell`, `packages/services`):** Add
    `SandboxConfig.egress = "none" | "policy" | "full"` (default still `"none"`
    for canary soak), the `axum`/`hyper` host `AF_UNIX` egress proxy, and the
    in-netns `lo` shim wired to `web.egress.before` for both `run_shell_command`
    and `wait_race`. *Gate:* Linux netns integration tests (allowed `CONNECT`,
    denied host, upload-cap abort, `env -u HTTP_PROXY` blocked, swapped
    `web_policy` governing shell, degraded-kernel fallback).
-   **M3.3 (`packages/shell` + configs):** After `dev` -> staging canary ->
    `daily driver`/`deployed` soak (`specs/self-hosting-tiers.md`), migrate
    `safe_shell` off the blunt `network_namespace = true` default onto
    `egress = "policy"`. Migrate all in-repo configs/callers; reject conflicting
    `egress` + `network_namespace`; retain deprecated `network_namespace`
    (`true` -> `"none"`, `false` -> `"full"`) with a warning for one `N-1`
    rollback window, then delete it in a follow-up CL. *Note:* If `packages/web`
    is not yet bundled in `imp/src/builtins.rs` (see §8 Q3), stock installs
    without `web_policy` loaded safely fail closed to `no_active_policy` (never
    open) with a diagnostic pointing to `[plugins]`; coordinate bundling before
    flipping the stock default so out-of-the-box users get working
    policy-governed egress.

--------------------------------------------------------------------------------

## 8. Open Questions

1.  **Default OSS `allow_hosts`:** Ship `allow_hosts = []` (zero baked-in vendor
    trust; ask once via AoD per domain), a small curated public docs/code
    starter list (e.g., `github.com`, `raw.githubusercontent.com`, `docs.rs`,
    `crates.io`), or `mode = "open"` for untainted `GET`/`HEAD`?
2.  **Default `taint_mode`:** Keep `"source_only"` (preserves `edit_file` and
    `store_reply` after `web_fetch`, relying on framing, `allow_hosts` clamping,
    and `AutoMode` scrutiny) or default `"strict_turn"` for non-interactive
    roles?
3.  **Default bundling in `imp/`:** Approve registering `packages/web` in
    `imp/src/builtins.rs` and `imp/src/default_config.rs` (`OSS_PLUGINS`, gated
    by `IMPROMPTU_OWNER_APPROVED_CORE=1`) prior to M3.3, or keep it
    `distribution = "external-only"` and opt-in via `[plugins].paths`?
4.  **Unifying `SafeNet` & `SafeMediaHttp`:** After M1, should `packages/net`'s
    `net.request.before` and `packages/flywheel`'s `SafeMediaHttp` migrate onto
    `web.egress.before` (and share one IP-classification helper in an L1 crate
    without violating G1) to eliminate duplicate SSRF tables?
5.  **Non-HTTP shell traffic & non-Linux hosts:** Should a post-M3 slice add
    SOCKS5 (for non-HTTP TCP) or macOS Seatbelt / container-level isolation
    where `CLONE_NEWNET` is unavailable, or keep `full` +
    `require_network_namespace` as the explicit contract?
6.  **Future `core/` config parity:** Should an owner-approved `core/` change
    later add `[agents.<id>.plugins.<group>]` overlays (with unioned-deny
    semantics) and `PluginPolicyConfig.replace = true`
    (`specs/concentric-trust-rings.md` §2)?
7.  **Direct crate ceiling for M3.2:** If `CONNECT` upgrades in M3.2 need direct
    `hyper`/`hyper-util` imports in addition to `axum` `0.8` + `reqwest` `0.13`,
    approve raising `MAX_WORKSPACE_EXTERNAL_CRATES` (`38`) in
    `tools/verify/doctor.sh` (or audit reusing `axum`-exposed primitives).

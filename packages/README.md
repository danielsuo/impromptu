# Impromptu Plugins Guide (`packages/*`)

Guide for extending Impromptu (`imp`) across `core/src/`, in-process
`packages/<name>/` crates (`register(&mut Context)`), and out-of-process
`plugin.toml` directories (`core::plugin`).

> **Sync Rule (Enforced by `doctor.sh`)**: Keep Section 4 in 1:1 parity with
> `packages/*` workspace crates, keep all cited paths/primitives accurate, and
> keep this file `<= 80` columns and strictly open-source pure.

## 1. How to Extend Impromptu

-   **Core kernel (`core/src/`)**: Event microkernel and substrate owning the 6
    event primitives (`Context`, `Event`, `Func`, `Source`, `emit`, `Plugin`),
    `EventQueue`, `core::config` (TOML/JSON5/JSONC section & asset helpers),
    `core::redact` (secret redaction), `core::watch` (`ConfigWatch`),
    `core::child` (`core/src/child.rs`: PGID tracking, `PR_SET_PDEATHSIG` +
    signal shutdown), `core::emit` (`EmitRouter`, `SchemeRouter`), `core::rpc`,
    `core::plugin` (manifest, discovery, supervision, `RuntimeBridge`), and
    pure zero-I/O slot ABI contracts (`core::{agent,pkg,protocol,state,tool}`).
    The turn loop lives in `packages/turn/`; zero SQL/storage-engine,
    domain-plugin, or UI implementations live in `core/`.
-   **Two-tier plugin architecture (`core/` + `packages/`)**: Impromptu has
    strictly two top-level code tiers (`core/` + `packages/`, with zero separate
    top-level contract or bundle directories; `specs/agent-runtimes.md`). Every
    offering implements `register(self, ctx: &mut Context)`, lives in its own
    `packages/<name>/` (`{src/, tests/, verifiers/, README.md, plugin.toml}`)
    directory, and reads its own `config.toml` section via
    `impromptu_core::config::try_load_config_section` (plus `config_schema`):
    -   *L1 substrate plugins* (`L1_SUBSTRATE_CRATES` in
        `packages/services/src/contracts/arch.rs`): `packages/store/`,
        `packages/turn/`, `packages/workspace/`, plus promoted `reqwest`-free
        `packages/models/` (`impromptu_models::wire` catalog/usage/quota types,
        with direct Gemini HTTP extracted into a peer `gemini` plugin) and thin
        `reqwest`-free `agents` coordinator (`impromptu_agents::wire` + JSON
        Schema for `[contracts] agent_runtime = 1`).
    -   *Peer L2/L3 feature, provider & agent-runtime plugins*: import only L0
        `core/` and L1 substrate crates (zero L2/L3-to-L2/L3 sibling imports
        and zero cross-plugin `packages/*/ui` imports), interacting over
        `core::rpc` v1, `Event`s, and `Store`. External coding agent CLIs
        (`claude`, `codex`, `acp`, `muse`, and external/overlay runtimes) are
        plain plugins declaring `[contracts] agent_runtime = 1`, composed into
        `[agents.<id>]` profiles alongside native `imp` and feeding the shared
        `effective_bucket_key` usage/quota pipeline.
-   **External `plugin.toml` plugins (`core::plugin`)**: Drop a plugin
    directory anywhere on disk (for package scaffolding use `imp pkg init`,
    `skills/create-package/SKILL.md`), point to it in `config.toml` under
    `[plugins].paths`, and declare static
    assets (`skills`, `widgets`, `commands`, `objects`, `layouts`, `tables`),
    optional `[contracts]`, `[config_schema]`, and `[setup]`
    (`specs/plugin-setup.md`), plus an optional `cmd` process (`tools`,
    `events` / `callbacks`, `emit`) in `plugin.toml`. `core::plugin` owns
    manifest/wire (`imp pkg schema`), discovery, and supervision,
    `imp/src/runtime/exec_plugins.rs` and `packages/turn/` wire turn execution,
    `packages/services/` owns
    `PluginHost`, `StorePluginBridge`, `AgentServices`, & `[setup]` readiness,
    `packages/models/` owns `models` & `quota` tables, `packages/swarm/` owns
    `Spawn` + Store-scoped coordination plugins, `imp/` owns
    `imp/recipes/store_swarm.toml`, and `imp/` + `clients/web/` wire plugin discovery to
    `Settings -> Plugins` + `/api/plugins*` + `/widgets/plugins/*`.

## 2. In-Process `register(&mut Context)` Guide

-   **Tools (`ctx.tool(Func::tool*)`)**: Model-callable JSON Schema tools.
-   **Callbacks (`ctx.on(name, events, f)`)**: Deterministic hooks ordered by
    `.with_priority(...)` and recorded in `Tape`.
-   **Event sources (`ctx.source(|ctx, q, stop| ...)`)**: Background tasks
    pushing `Event`s onto `EventQueue`.
-   **Scheme routing (`NetEvents` / `core::emit`)**: `EmitRouter`
    (`core/src/emit.rs`) and `NetEvents` (`packages/net/src/lib.rs`) bind
    `unix://` and `http(s)://` outbound `Func` transport routes.
-   **Bundled skills (`BundledSkills`)**: Inject inline or on-disk `SKILL.md`
    entries via `impromptu_skills::BundledSkills`.
-   **Store tables (`packages/store/src/orm.rs`)**: Typed Store tables using
    `TableSchema` / `store_table!`.
-   **Conversation vs. Tape boundary (`packages/store/`, `clients/web/`)**: Internal
    `model.thought`, `model.chunk`, and `tool.*` deltas stay in `Tape` /
    `TraceDb` (`packages/tape/src/trace_db.rs`, queried by `clients/web/` over
    `impromptu-tape` `core::rpc`); user-facing replies go through `Store`
    `message` nodes (`reply_in_store` / `query_conversation`).
-   **UI components (`clients/web/components/`, `clients/web/static/`)**: Light-DOM custom
    elements over `@imp/core/*` and `@imp/theme/*`.

## 3. Out-of-Process (OOP) `plugin.toml` Contract

-   **Discovery**: `[plugins].paths` / `[plugins].roots` and `[plugins.*]`
    `allow` / `tables_allow` ACLs (`core/src/plugin/`).
-   **CI Compat**: `imp pkg compat` checks manifests and `MethodSpec`s
    against `core::rpc` v1 and emits dry-run patches / issue payloads.
-   **Modalities**: `blocking` (awaited `Result`), `async` (background +
    `emit`), and `observe` (fire-and-forget bounded `try_send`).
-   **Invocation**: Persistent NDJSON child (default) or one-shot `cmd`.
-   **Service contracts (`[contracts]`)**: Multi-provider `core::rpc` v1 seams
    such as `diff_provider = 1` and `agent_runtime = 1` (typed Rust `::wire`
    modules + Draft 2020-12 JSON Schema export via `imp pkg schema`;
    `specs/agent-runtimes.md`).
-   **Setup, secrets & readiness (`[setup]`)**: Declarative
    `[[setup.requires_binaries]]` (with `DoorClass::OneWay` install/uninstall
    receipts and `require_any_binary` for multi-preset CLIs; never auto-run on
    enable), `[setup.auth]` (non-interactive probe, login/device-code,
    `satisfies_secrets`), and `[[setup.secrets]]` (OS keychain primary + `0600`
    AEAD vault fallback + read-only env; scoped post-scrub child-env injection,
    exact-literal `core::redact` scrubbing, zero plaintext in `config.toml` /
    `Store` / logs / `argv`). Evaluates to 6-state `PluginSetupState`, drives
    the Workbench Setup Banner and auto-clearing `INBOX_KIND_SETUP_REQUIRED`
    `Inbox` card, and integrates with `imp pkg setup`, `imp secret`
    (TTY prompt or `--stdin`, never `--value`), `imp status --check`, and
    `skills/create-package/SKILL.md` (`specs/plugin-setup.md`).

## 4. Current Plugin Catalog (`packages/*`)

-   **`acp`** (`packages/acp/`): Universal Agent Client Protocol (ACP) v1 peer
    agent runtime (`impromptu-acp`, `inproc` + `oop`, `reqwest`-free,
    `[contracts] agent_runtime = 1`) over stdio JSON-RPC 2.0 with built-in
    presets (`agy`, `gemini`, `opencode`, `muse`), custom `[plugins.acp]`
    profiles, fail-closed permission/elicitation bridging, and `UsageBridge`.
-   **`agents`** (`packages/agents/`): Thin L1 substrate coordinator
    (`impromptu-agents`, `reqwest`-free) and pure-data `impromptu_agents::wire`
    contract (`[contracts] agent_runtime = 1` + JSON Schema), Plugin-vs-Agent
    composition, Store session/Tape/Inbox broker, and unified `UsageBridge`.
-   **`claude`** (`packages/claude/`): Native Claude Code peer agent runtime
    (`impromptu-claude`, `distribution = "external-only"`, `[contracts]
    agent_runtime = 1`) bridging PGID-isolated bidirectional stdio `stream-json`
    (`control_request`/`control_response`, hooks, skills, subagents, ephemeral
    `0600` `--mcp-config`, `CLAUDE_CODE_DISABLE_CRON=1`, and disjoint token,
    `rate_limit_event` 5h/7d, and incremental JSONL transcript usage).
-   **`codemode`** (`packages/codemode/`): Opt-in (`default_enabled = false`)
    `plugin.toml` + `CodeMode` (`impromptu-codemode`, `inproc` + `oop`,
    `tools.invoke`) exposing `tool_search` (`read`) and bounded `boa_engine`
    JavaScript `tool_execute` (`two_way`) with only `search(...)` and
    `call(tool_name, args)` bindings routed through `invoke_tool_checked`.
-   **`codex`** (`packages/codex/`): Opt-in (`default_enabled = false`,
    `distribution = "external-only"`, `[contracts] agent_runtime = 1`)
    `plugin.toml` + `Codex` / `CodexRuntime` (`impromptu-codex`, `reqwest`-free,
    `inproc` + `oop`) driving pooled `codex app-server` JSON-RPC 2.0 over stdio
    (`thread/{start,resume,fork,rollback}`, `turn/{start,steer,interrupt}`,
    interactive approval/question/elicitation relay, non-mutating per-session
    MCP overrides, `account/rateLimits` quota + shared `OPENAI_API_KEY`
    `key_fp8` vs isolated `codex:sub:<account>` buckets, and `[setup]`).
-   **`compaction`** (`packages/compaction/`): Non-native `plugin.toml`
    `CompactionRuntime` (`impromptu-compaction` NDJSON plugin: `step.start` /
    `step.done` proactive compaction, `model.error` retry + `StatePatch`).
-   **`computer`** (`packages/computer/`): Opt-in (`default_enabled = false`,
    `distribution = "external-only"`) `plugin.toml` + `Computer` /
    `ComputerPolicy` (`impromptu-computer`, `inproc` + `oop`) providing
    `DisplayBackend` / `AccessibilityBackend`, direct CDP `browser` backend,
    normalized `0..1000` HiDPI/zoom capture, SSRF/grant/sensitive-action gates,
    monotonic turn taint, and rolling `keep_last_screenshots` pruning.
-   **`cron`** (`packages/cron/`): Non-native `plugin.toml` `Cron` scheduler
    (`impromptu-cron` NDJSON binary) loading `[[cron]]` via `IMP_CONFIG_PATH`.
-   **`diff`** (`packages/diff/`): Provider-agnostic Diff Mode `plugin.toml` +
    `Diff` / `DiffGraphSchemas` (`impromptu-diff`, `inproc` + `oop`) owning
    `DiffProvider` / `ReviewProvider` schemas, `patch:` / `jj:` adapters,
    100%-coverage `ChangeTour`, multi-party review sync & re-anchoring, and
    idempotent comment-to-task RPCs.
-   **`feedback`** (`packages/feedback/`): Non-native `plugin.toml` + `Feedback`
    (`impromptu-feedback`, `inproc` + `oop`) owning UI feedback persistence
    (`feedback` nodes, `UiBlob` validation, `FeedbackStatus`), `turn.start`
    summary injection, and `feedback_{submit,list}` tools (task promotion is
    owned exclusively by `packages/flywheel`).
-   **`flywheel`** (`packages/flywheel/`): Store-scoped `plugin.toml` +
    `Flywheel` / `LandingGate` / `WorkspaceCleaner` (`impromptu-flywheel`,
    `inproc` + `oop`) owning Impromptu's self-hosting flywheel: the fail-closed
    landing gate, automatic & on-demand ephemeral worker / agent-state-dir /
    clean-workspace / scratch self-cleanup (`flywheel_cleanup`), and the unified
    `flywheel` development & UI skill (`packages/flywheel/skills/flywheel/`).
-   **`fs`** (`packages/fs/`): Non-native `plugin.toml` (`impromptu-fs`)
    providing `Fs` (`read_file`, `edit_file`, `glob`, `grep`), pluggable
    `ReadOperations`, `would_refuse`, head+tail spillover, `notify` file watcher
    (`fs_watch`, `fs_unwatch`, `fs_list_watches`), `fs.changed` hot-reload
    events, and `watched_paths` `Store` table sync.
-   **`gemini`** (`packages/gemini/`): Peer Gemini Developer API model provider
    plugin (`impromptu-gemini`, `plugin.toml`, `[contracts] model_provider = 1`)
    with `GeminiModel`, `GeminiRuntime`, `gemini_discover`, wire codecs, retry
    handling, and typed `impromptu_models::wire::CatalogDelta` emission.
-   **`git`** (`packages/git/`): Store-free `plugin.toml`
    (`distribution = "external-only"`, `[contracts] diff_provider = 1`) + `Git`
    (`impromptu-git`, `inproc` + `oop`) serving `diff_provider/*` and
    `git/format_patch_{export,parse}` RPCs over PGID-isolated `git` (live
    scopes, commits, ranges, stacks, worktrees, patch bundles, context, blame,
    blobs, isolated snapshots with read-only sidecar fallback, and interdiffs).
-   **`github`** (`packages/github/`): Opt-in (`default_enabled = false`)
    `plugin.toml` + `Github` (`impromptu-github`, `inproc` + `oop`) providing
    incremental Store-backed GitHub Issues/comment sync (`ETag`/`since` +
    `Retry-After` backoff), idempotent commenting, label/state updates, commit
    landing checks, author trust provenance, and fail-closed `public_safe` leak
    guards (`github_{issue_list,issue_get,issue_comment,issue_update,
    commit_lookup}`).
-   **`tasks`** (`packages/tasks/`): Standalone Store-backed Task hierarchy &
    DAG plugin (`impromptu-tasks`, `inproc` + `oop`) owning `TaskStatus`,
    `tasks:seq` / `tasks:dag_epoch` CAS counters, fail-closed `task_dag`
    (`subtask_of`, `depends_on`, `derived_from`, `MAX_TASK_DEPTH = 8`, single-
    commit batched ancestor rollup), `task_*` tools, `[plugins.tasks]` badge
    evaluator, hybrid grouping (`task_organize`), and bounded `task_freshness`
    sweeps.
-   **`knowledge`** (`packages/knowledge/`): Non-native `plugin.toml` +
    `Knowledge` (`impromptu-knowledge`, `inproc` + `oop`) providing
    Store-backed versioned artifacts (`artifact` + `artifact_version` nodes,
    `<= 20` revisions, CAS updates, `StoreBlob` reads), hybrid fuzzy search
    (BM25 + Damerau-Levenshtein + character trigrams, `<= 160`-char snippets),
    and `turn.start` shared-decision prompt injection.
-   **`mcp`** (`packages/mcp/`): Stateless OSS-pure MCP client plugin
    (`impromptu-mcp`, `plugin.toml`) connecting `stdio` and Streamable-HTTP
    servers with output-size guards, namespaced `mcp.<server>.<tool>` tools,
    resources/prompts tools, and `mcp.*` server notification events.
-   **`models`** (`packages/models/`): L1 model/quota/usage substrate and
    provider-neutral catalog plugin (`impromptu-models`, `plugin.toml`, zero
    `reqwest`) exposing `impromptu_models::wire` (quota, usage, and catalog
    schemas), decoupled `[[groups]]` (`models`, `quota_guard`), `models` /
    `quota_profiles` (`Vec<QuotaConstraint>`) / `quota_snapshots` tables,
    virtual-model & `advisor` routing, and the unified `CatalogDelta` applier.
-   **`net`** (`packages/net/`): Non-native `impromptu-net` (`plugin.toml`,
    `src/bin/net.rs`) inbound `/events` source + `NetEvents` (`wire_client`,
    `EventRouter`).
-   **`postgres_store`** (`packages/postgres_store/`): Opt-in pure-Rust
    PostgreSQL `StoreBackend` plugin (`impromptu-postgres-store` /
    `impromptu_postgres_store`, `[contracts] store = 1`, `default_enabled =
    false`) — multi-tenant `scope`-isolated nodes/edges/events/blobs/ORM
    tables (`JSONB` + GIN containment, atomic single-transaction CAS, keyset
    pagination, advisory-locked idempotent migrations, and live
    `LISTEN`/`NOTIFY` push with poll catch-up). Activated via `[store] backend
    = "postgres"`, `postgres://` / `postgresql://` URLs, or `imp state
    --backend postgres --database-url <url>`.
-   **`services`** (`packages/services/`): Shared headless runtime bootstrap
    (`AgentServices`, `StartupDiagnostic`), `PluginHost`, `plugin_config`,
    `ToolPolicy` (`packages/services/src/policy/mod.rs`), `get_input`
    (`packages/services/src/input.rs`), `Rbac`, `settings_patch`, `auto_update`,
    and the Store-backed OOP plugin bridge (`StorePluginBridge`,
    `PluginRecord`) used by `imp/` (and dev-only by `clients/web/` tests).
-   **`skills`** (`packages/skills/`): Non-native `impromptu-skills`
    (`plugin.toml`) + `Skills` discovery (`SKILL.md` / `[skills].paths`),
    `BundledSkills`, `SkillsSyncState`, `allowed_tools`, and `Store` sync
    (`sync_plugin_skills`).
-   **`slack`** (`packages/slack/`): Opt-in (`default_enabled = false`)
    `plugin.toml` + `Slack` (`impromptu-slack`, `inproc` + `oop`) bridging
    Slack's AI Agent/Assistant panel, DMs, and channel `@mention` threads
    bidirectionally with `Store` threads over local-first Socket Mode or an
    optional HMAC-SHA256 Events API webhook, with `SecretStore`-backed
    `[setup]` (`slack/auth_test`), `manifest.yaml`, and Markdown-to-`mrkdwn`
    chunking.
-   **`speech2text`** (`packages/speech2text/`): Built-in `plugin.toml`
    (`impromptu-speech2text`) and `Speech2Text` plugin owning Omnibox
    streaming voice dictation (non-clobbering Web Speech + `stopOnSend`),
    hot-reloaded `[plugins.speech2text]` config schema, and the pluggable
    `TranscribeBackend` contract (`OssTranscribeBackend` + server fallback).
-   **`store`** (`packages/store/`): Unified tag-native coordination graph &
    `core::Plugin` (`default = []` zero-`rusqlite`/zero-`clap` client +
    `MemoryBackend`; opt-in `sqlite` feature enabling SQLite WAL
    `SqliteBackend`, `impromptu-store`, and `store_cli`), canonical
    human/agent principal helpers (`src/backend.rs`; `Actor` nodes live in
    `packages/swarm/src/actors.rs`), first-class `Node.tags` +
    `AddTags`/`RemoveTags` + structural node/tag merge (`src/tags.rs`),
    `store.commit.before` / `store.commit.after` hook pipeline + `StateFn`
    adapter + `StoreMeta.after_cursor` (`src/hooks.rs`), `ProtectedWrites` +
    HMAC capability-token OOP auth (`src/policy.rs`, `src/rpc_server.rs`),
    `*scratch*` snapshot simulation, and `StoreAdapter` / `StoreRouter` /
    `StoreWatcher`.
-   **`store_http`** (`packages/store_http/`): Opt-in
    (`default_enabled = false`,
    `distribution = "external-only"`) domain-free versioned HTTP/SSE Store
    server (`impromptu_store_http`, `StoreHttpServer`, `AuthBackend`,
    `ProjectionRegistry`, `SseEventRing`) over `impromptu_core` and
    `impromptu_store` with `HelloResponse` v2, atomic CAS commits, bounded
    reads/queries/`table_revs`, 6-part weak `ETag` `304`, fenced leases,
    content-addressed blobs, and ACL-filtered SSE with `Last-Event-ID` resume
    and `resync`.
-   **`swarm`** (`packages/swarm/`): Store-free `Spawn` + `SpawnLimits`
    (`default = []`; `agent_spawn`/`agent_send`/`agent_stop`/`agent_list`,
    `InProc`/`Process`/`Remote`, `spawn.*` lifecycle) plus opt-in `store`
    feature (`ActorBridge`, `TaskDag`, `ReviewGate`, `WakeRouter`, `PathLocks`,
    `PoolCaps`, `AttentionCap`, `Swarm`, and OOP `impromptu-swarm` binary).
-   **`tape`** (`packages/tape/`): Non-native `plugin.toml` (`impromptu-tape`
    with `turn.start` `StatePatch` restore + `trace/*` `core::rpc` handlers),
    `TraceDb`, `prune_tapes`, `trace`, and `replay`.
-   **`telemetry`** (`packages/telemetry/`): Non-native `plugin.toml`
    (`impromptu-telemetry`) running secret-redacted `Console`, `JsonlOutput`,
    `Telemetry` writer (`Tracing` consolidated into `Telemetry` and `Tape`
    `trace`; `stats()` in `packages/telemetry/src/lib.rs`).
-   **`turn`** (`packages/turn/`): Turn state machine (`Turn`,
    `TurnConfig`, `run_turn_loop`, `run_single_turn_prompt`) and non-native
    `plugin.toml` (`impromptu-turn`) running `turn.start`, `steer`, and
    `turn.done` callbacks over `core::kernel` and `core::rpc`.
-   **`shell`** (`packages/shell/`): Non-native `plugin.toml`
    (`impromptu-shell`)
    providing `Shell` (`run_shell_command`), `BashOperations`,
    `would_refuse`, `LoopBreaker`, declarative `[[tools]]` / `[[sources]]`,
    `shell_guard`, and `HeadTail` `shell_output` (`ToolPolicy` and `get_input`
    live in `packages/services/src/policy/mod.rs` and
    `packages/services/src/input.rs`).
-   **`views`** (`packages/views/`): Standalone first-party `plugin.toml`
    (`distribution = "external-only"`) + `Views` / `ViewsSchemaProvider`
    (`impromptu-views`, `inproc` + `oop`) owning CAS-versioned `view_class`,
    `view_revision`, `view_instance`, and `view_record` schemas and tools,
    `PerTierLayoutDeltas` move/promote, atomic `.view.json` disk mirror sync,
    Ring 3b/tainted read-only clamping, and 3-phase crash-safe deletion with
    `.trash/` journal recovery.
-   **`workbench`** (`packages/workbench/`): Built-in `plugin.toml`
    (`impromptu-workbench`) and `Workbench` plugin owning the canonical
    Workbench shell (`/`, `packages/workbench/ui/layouts/default.layout.json`),
    icon-only eyes-top/hands-bottom chrome, context-targeted Omnibox with
    per-target
    drafts and FIFO outbox, secret-masked Feedback with lazy canvas annotator,
    unified sparse Settings (including Pairing Mode QR and 7 independent Model
    Provider sections), plugin-owned `[[ui.shortcuts]]` keymap, and domain-free
    peer-plugin view/slot contributions (zero sibling plugin dependencies).
-   **`workspace`** (`packages/workspace/`): Standalone, non-prescriptive
    `plugin.toml` (`impromptu-workspace`) and `Workspace` plugin exposing
    `workspace_{create,list,diff,sync,merge,gc}` over a pluggable
    `WorkspaceBackend` trait (`GitWorktree` and `TempDir`), refusing dirty or
    unmerged deletion unless `force: true`.

## 5. First-Party v2 Packages (`package.toml`)

Alongside the 34 `plugin.toml` crates in Section 4, `packages/` houses four
six-slot v2 `package.toml` packages (`specs/packages.md`):

-   **`cos`** (`packages/cos/`, `impromptu_cos`): Opt-in Chief of Staff
    protocol (cross-package event triggers, durable loops, commitments, and
    staged drafts; `specs/cos.md`).
-   **`insights`** (`packages/insights/`, `impromptu_insights`): Proactive
    friction diagnosis, `Lightbulb` idea generation, dream-observation
    distillation, and `SKILL.md` read-telemetry pruning audits.
-   **`media`** (`packages/media/`, `impromptu_media`): Opt-in public-only
    external media acquisition, two-stage distillation, outbound leak firewall,
    and human-triaged proposal filing.
-   **`imp`** (`packages/imp/`, non-Cargo manifest package): Optional
    agent-callable Impromptu inspection, isolated preview sandbox, and
    Owner-gated update/package tools.

Keep Sections 1-5 synced with `core/src/` and `packages/<name>/`, and keep this
file strictly `<= 80` columns and open-source pure.

# `impromptu_skills` (`plugins/skills/`)

Non-native `plugin.toml` (`impromptu-skills`) NDJSON plugin plus shared
`SKILL.md` YAML frontmatter parser, JSON5 manifest loader, workspace skill
discovery, turn-matched instruction injector, and Store ORM helpers.

## Capability

-   `plugin.toml` + `impromptu-skills` (`src/bin/skills.rs`, `src/plugin.rs`,
    `src/handlers.rs`, `src/guards.rs`):
    Non-native `core::plugin` NDJSON binary declaring `on_timeout = "fail_open"`
    blocking callbacks on `app.start` (`timeout_ms = 20000`, injecting
    `AGENTS.md` sections + seeding `SkillsState`), `turn.start`
    (`timeout_ms = 10000`, reading `skills.config`, `skills.bundled`,
    `skills.paths`, `skills.selection`, `skills.decisions`, and returning
    `StatePatch { append_system, append_messages, plugin_state_patch }`),
    `turn.done` (`timeout_ms = 10000`), `tool.call` (`timeout_ms = 5000`,
    enforcing restrictive `deny_tools`, `deny_arg_patterns`, `allowed_tools`,
    and `require_verifiers_for` rules), and `tool.done` (`timeout_ms = 5000`,
    recording completed `verifiers`). Wired automatically by `imp` via
    `ExecPlugins` unless disabled under `[plugins.skills]`.
-   `SharedDecisions` / `read_shared_decisions` / `src/guards.rs`: Queries
    `Store` `kind = "decision"` nodes (`skills.decisions`) and matches them
    (plus `SKILL.md` `roles`, `paths` globs, `tasks`, `tags`) against the
    turn's role, referenced paths, task ID, and user prompt as turn-scoped
    `<skill_hint>` tail deltas without busting `messages[0]` or `tools[]`.
-   `Skills` / `SkillsConfigState` / `src/isolation.rs`: Configuration & catalog
    builder (`paths`, `fallback_paths`, `workspace`, `enforce_allowed_tools`,
    `skip_agents_md`, `no_global_skills`) plus `IMP_SKILLS_ISOLATED` /
    `IMP_NO_USER_SKILLS` host-global `~/.config/{impromptu,swarm}` & `~/.gemini`
    filtering, repo-bounded `detect_workspace_root`, local `verifiers/` path
    rewriting, and `to_config_state` / `populate_state_in` /
    `handle_app_start` / `handle_turn_start` (fails closed on malformed
    `[skills]`).
-   `BundledSkills`: `TypedPluginState` stored in
    `plugin_state["skills.bundled"]` allowing compile-time and runtime plugins
    to bundle `SKILL.md` paths, skill directories, `skills.json` manifests, or
    inline `Skill` definitions into the active catalog, turn matching, and
    `allowed_tools` enforcement, plus `attach_skills` / `attach_skill_paths`
    for external selection/catalog sync.
-   `SkillsState` / `SkillsSyncState` / `SkillTurnUsage`: Typed
    `plugin_state["skills"]` state (`TypedPluginState::KEY = "skills"`)
    recording `loaded_count`, `invocable`, `injected_skills`,
    `allowed_patterns`, `origin_counts`, and per-turn `turn_usage` (`name`,
    `origin`, `source`, `path`, `via`, `mode` = `"hinted"` | `"injected"` |
    `"matched"`, `trigger`, `matched`), plus `plugin_state["skills.sync"]`
    (`SkillsSyncState::KEY = "skills.sync"`) locking the session's static
    skill index (`frozen_index`), frozen `allowed_patterns`, and
    `last_sent_selection_digest` so `messages[0]` and `tools[]` remain stable
    across turns. When `enforce_allowed_tools = true`, the tool allowlist is
    locked at turn 1: tools declared only by skills enabled or matched on
    turns 2..N stay filtered/blocked until a new session starts (surfaced in
    `<skills_delta>` / `<skill_hint>`).
-   `Skill` / `SkillOverlayMode` / `parse_skill_markdown` /
    `read_composed_skill_body` / `src/markdown.rs` / `src/watch.rs`:
    Parses and strictly validates `SKILL.md` YAML frontmatter (`<= 256 KiB`,
    valid skill names, no traversal, strict `mode: replace | append` enum),
    composes higher-precedence `mode: append` delta overlays additively onto
    base skills bottom-to-top (preserving base frontmatter/body, appending
    overlay bodies, unioning additive lists, optional `description_append`,
    recording `overlay_paths` in `<available_skills>` / `<skill_hint>` /
    `<skills_delta>` / pinned skill blocks, and rejecting orphan `mode: append`
    overlays cleanly), caches stat keys via `impromptu_core::config::watch`
    (`SkillCatalogWatch`), hot-reloads valid mid-lifetime updates via
    `<skills_delta reloaded="...">` (with path, overlay paths, changed
    description, and a concise re-read cue, keeping turn-1 prefix + tool
    schemas frozen by default), supports explicit opt-in cache-busting refresh
    via `skills/reload` RPC (`bust_cache: true`), `turn.start` `bust_cache:
    true`, or `/skills reload --bust-cache` to unfreeze/refresh the pinned
    catalog, `pinned_skills`, and `allowed_patterns` without process restart,
    and atomically rolls back to `last_good_catalog` with
    `<skills_reload_error>` on invalid edits without restarting actors.
-   `load_skills` / `load_skills_with_roots` / `src/discovery.rs`: Discovers
    `SKILL.md` files and JSON/JSON5/TOML manifests (`skills`, `entries`,
    `inherits`, `include_only`, `exclude`, custom prefix roots) via
    `impromptu_core::config` (following symlinked skill directories/files up to
    depth 3), with workspace skills (`.agents/skills`, `skills`) overriding
    static and plugin-bundled entries of the same name.
-   `match_turn_skills` / `render_skills_prompt`: Renders a compact 1-line
    available-skills catalog (`name: 1-line description (path: ...)`) into the
    frozen session system prompt, coalesces mid-session skill toggles into at
    most one `<skills_delta .../>` tail `Message::user` at `turn.start`, and
    emits lightweight `<skill_hint .../>` tail pointers so file-backed
    `SKILL.md` bodies are read on demand via `read_file` rather than injected
    into `messages[0]`.
-   **Store Persistence (`src/store.rs`, `src/store_migration.rs`,
    `src/store_paths.rs`, `src/store_decisions.rs`, feature `store`, on by
    default)**:
    Optional `impromptu_store` dependency gated behind `#[cfg(feature =
    "store")]` (`default = ["store"]`). Pure `Skills` discovery, prompt
    injection, and the `attach_skills` / `attach_skill_paths` closure seams
    compile and test with `--no-default-features` and zero `impromptu_store`
    dependency. When `store` is enabled, provides typed `store::Skill`,
    `RoleSkill`, `AgentSkill`, and `SkillPath` (`store_table!`, `"skills"` /
    `"role_skills"` / `"agent_skills"` / `"skill_paths"` tables), idempotent
    config seeding, legacy `"skills"` node migration plus optional
    caller-supplied `migrate_legacy_agent_skills` callback (zero hardcoded
    `"agents"` table reads), dynamic add/toggle/remove helpers,
    `sync_plugin_skills` (syncing active plugin `skill_paths` / inline
    `[[skills]]` and pruning disabled plugin entries),
    `DynamicSkillPaths`, and canonical Skill Paths UI CRUD in
    `assets/widget.ts` (`window.IMP_SKILLS_PATHS.mount`, mounted by Settings
    and reused by the standalone `skills` widget). `plugin.toml` also declares
    `[[objects]]` (`skills`, `default_enabled = false`) for optional omnibox
    skill lookup.

## Usage

```toml
# Optional explicit OOP configuration (built-in by default in `imp`):
[plugins]
paths = ["/path/to/impromptu/plugins/skills"]

[plugins.skills]
allow = ["events.blocking"]
```

## Build & Test

-   Library & Binary: `:impromptu_skills` (`crate_features = ["store"]`) and
    `:impromptu-skills` (`src/bin/skills.rs`, `plugin.toml`)
-   Behavioral tests: `:skills_test` (`tests/skills_test.rs`, pure `Skills`
    + NDJSON tests running under default features and `--no-default-features`)
    and `:skills_store_test` (`tests/skills_store_test.rs`, `required-features
    = ["store"]`)

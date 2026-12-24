# `plugins/tasks` (`impromptu_tasks`)

Standalone, OSS-clean `Tasks` plugin (`pub struct Tasks`, binary
`impromptu-tasks`) implementing the unified recursive `task` model,
bidirectional `derived_from` message provenance, fail-closed `task_dag`
containment and dependency policies, single-commit batched container rollups,
configurable badge evaluation, and hybrid bottom-up clustering
(`specs/tasks.md`).

-   **Zero cross-plugin coupling:** depends only on `impromptu_core`,
    `impromptu_store`, and `impromptu_turn` (no dependency on `swarm`,
    `flywheel`, `pulse`, `workbench`, or `ui`).
-   **Groups:**
    -   `tasks` (`scope = "agent"`, `kind = "capability"`): `task_link`,
        `task_decide`, `task_organize`, `task_readiness` (plus `task_create`,
        `task_update`, `task_get`, `task_list`, and `task_review` by default
        when `expose_task_crud = true`).
    -   `task_dag` (`scope = "store"`, `kind = "policy"`): `store.commit.before`
        and `store.commit.after` validation and batched rollups.
    -   `task_organize` (`scope = "store"`, `kind = "policy"`): `cron.tick`
        clustering and proposals.
    -   `task_freshness` (`scope = "store"`, `kind = "policy"`, default off):
        optional bounded `trace.task_nudge` fallback on `cron.tick`.

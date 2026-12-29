# `packages/views` (`impromptu_views` / `impromptu-views`)

Standalone, OSS-pure Views registry and lifecycle plugin implementing
`specs/views.md` over `impromptu_core` with zero normal `impromptu_store`
dependency, zero sibling L2 plugin edges, and zero
`store.commit.before` hooks:

-   `ViewsSchemaProvider` (`register_views_graph_schemas`): registers
    `view_class`, `view_revision`, `view_instance`, `view_record`,
    `view_annotation`, `view_saved_filter`, `view_rollup`, and
    `view_deletion_journal` plus typed edges on `GraphSchemaRegistry`.
-   `ViewsEngine` & `ViewsPolicy`: CAS-versioned View Class, revision,
    instance (including `PerTierLayoutDeltas`), and `view_record` (`<= 5,000`
    rows/class) CRUD; Ring 3b/tainted read-only clamping; dashboard UX and
    query-bound gates; atomic `<ui_dir>/widgets/<slug>.view.json` mirror synced
    by canonical `spec_sha256`.
-   Safe deletion & recovery: isolated `view_instance_delete` soft-close/restore
    and 3-phase crash-safe `view_class_delete_plan` + `view_class_delete`
    (`block_if_active` / `detach_snapshot` / `cascade_remove` x `retain` /
    `export_then_purge` / `trash_then_purge` / `purge_now`) with `.trash/`
    confinement and idempotent `view_deletion_journal` replay.
-   `Views` + `impromptu-views`: manifest-declared `view_*` tools and `views/*`
    `core::rpc` v1 methods with OpenAPI/Gemini-clean JSON Schemas.

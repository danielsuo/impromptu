# `packages/diff` (`impromptu_diff` / `impromptu-diff`)

Provider-agnostic Diff Mode core plugin (`specs/diff-mode.md`) exposing `Diff`
(agent capability group `diff`), `DiffGraphSchemas` (`GraphSchemaProvider` on
`ProtectedWrites` / `GraphSchemaRegistry` with zero `store.commit.before`
hooks), and `DiffPolicy` transition checks, plus the standalone `impromptu-diff`
out-of-process JSON-RPC v1 server.

## Responsibilities

- Canonical `schema_version = 1` wire contracts for `DiffProvider` and
  `ReviewProvider` (`ChangeRef`, `change_key`, `ChangeSnapshot`, `FileDiff`,
  `DiffHunk`, `DiffLine`, `ReviewState`, `ReviewSyncDelta`, `ChangeTour`,
  `CommentAnchor`, `ResolvedAnchor`).
- Built-in immutable `patch:` (unified diff, `format-patch` series, and
  `blob:<sha256>`) and read-only `jj:` adapters with strict path/revision input
  validation, `FileCategory` + `orphan_dist_only` stats, and bounded large-diff
  truncation receipts, plus `diff/ingest_snapshot` caching for external
  `DiffProvider` plugins.
- Pure 100%-coverage `normalize_and_verify_tour` (`1:1` disjoint `hunk_refs` +
  `file_only_refs` + changed-line parity), deterministic fallback, zero-tool
  synthesized/hybrid tour validation, and revision-pinned `diff_tour` and
  `diff_progress` Store nodes.
- Non-destructive `diff/ingest_review` (`drev:<change_key>`,
  `dcmt-ext-<sha256_32hex>`), pure 7-kind `reanchor_comment`, Axiom-2
  `DiffGraphSchemas` + fail-closed `DiffPolicy` transition checks (immutable
  anchors, `local_only` publish block, non-human self-resolve veto, non-empty
  typed edge kinds), and `client_op_id`-idempotent, human-gated
  `diff/submit_review` comment-to-task creation.

## Boundaries

Depends only on `impromptu_core` (`impromptu_store` is dev-only for tests). Sole
owner of `diff:` and `change:` tag prefixes; emits `await_targets` on lifecycle
events without touching wait-tag ownership, and structurally omits landing or
merge actions.

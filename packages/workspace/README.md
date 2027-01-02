# `impromptu_workspace` (`packages/workspace/`)

Standalone, non-prescriptive workspace lifecycle plugin (`Workspace`
implementing `impromptu_core::Plugin`, plus the `impromptu-workspace` NDJSON
out-of-process binary).

## Design

-   **Mechanism only**: Registers six explicit tools and zero `spawn.*`,
    `turn.*`, or `EmitRouter` hooks. Agents decide when to inherit their working
    directory, fork an isolated checkout, sync/merge, or garbage-collect.
-   **Pluggable backends (`WorkspaceBackend`)**: Ships `GitWorktree`
    (`"git_worktree"`) and `TempDir` (`"tempdir"`), with
    `Workspace::with_backend` prepending custom backends ahead of the defaults
    and `Workspace::serve_on_builder` sharing out-of-process tool registration
    without
    handler duplication.
-   **Sidecar registry (`WorkspaceRegistry`)**: Persists `WorkspaceInfo`
    (`uri = "workspace://<backend>/<id>"`) atomically under
    `<root_dir>/registry/<id>.json` without polluting source repositories.
-   **Fail-closed deletion**: `workspace_gc` refuses deleting any workspace with
    staged, unstaged, or untracked changes or unmerged commits unless
    `force: true` is passed explicitly.

## Tools (`[[groups]] name = "workspace"`)

| Tool               | Door      | Summary                                   |
| ------------------ | --------- | ----------------------------------------- |
| `workspace_create` | `two_way` | Create or `fork: true` a workspace        |
:                    :           : directory                                 :
| `workspace_list`   | `read`    | List managed workspaces with live         |
:                    :           : dirty/head status                         :
| `workspace_diff`   | `read`    | Inspect changed files and bounded unified |
:                    :           : diff                                      :
| `workspace_sync`   | `two_way` | Rebase/sync onto a revision (aborts on    |
:                    :           : conflict)                                 :
| `workspace_merge`  | `two_way` | Merge via `fast_forward`, `rebase`,       |
:                    :           : `squash`, `three_way`                     :
| `workspace_gc`     | `one_way` | Delete by `id` or `prune_clean`           |
:                    :           : (dirty-protected)                         :

## Configuration (`[workspace]`)

-   `root_dir`: Sidecar storage directory (default `<state_dir>/workspaces`).
-   `command_timeout_ms`: Subprocess timeout in ms (default `60000`).
-   `max_copy_bytes`: Maximum bytes copied when `fork: true` (default 256 MiB).

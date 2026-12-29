# `impromptu_git` (`packages/git/`)

Store-free, standalone OSS Git `DiffProvider` plugin (`Git` implementing
`impromptu_core::Plugin`, plus the `impromptu-git` NDJSON JSON-RPC binary)
implementing `specs/diff-mode.md` §§4.2–4.4 and §5 (`schema_version = 1`,
`[contracts] diff_provider = 1`, `distribution = "external-only"`).

## Capabilities & Targets

-   **Live scopes**: `git:@worktree` (tracked + non-ignored untracked vs
    `HEAD`), `git:@staged` (index vs `HEAD`), `git:@unstaged` (working tree vs
    index + non-ignored untracked), and `git:@head`. Unborn repositories diff
    against Git's empty tree without creating or mutating `.git/index`.
-   **Commits, ranges & stacks**: `git:<rev>`, `git:<a>..<b>`, `git:<a>...<b>`
    (`merge-base`), and `git:stack:<base>..<tip>` (plus auto-detected local
    stacked branches via `ChangeStack`).
-   **Linked worktrees**: `git:wt:<id>:<target>` validated against
    `git worktree list --porcelain` and shared `--git-common-dir` (or configured
    `allowed_roots`).
-   **Patch bundles & `format-patch`**: `git:patch:<rel_path>` (and `#<n>` for
    multi-patch series) reads confined `PatchBundle` directories (`patch.diff`,
    optional `manifest.json`, optional `media/`) and `git format-patch` mbox
    files with `mutable = false`, enabling context only when `base_rev` exists
    locally. Also exposes `git/format_patch_export` and
    `git/format_patch_parse`.
-   **Isolated snapshots**: `diff_provider/snapshot_capture` writes via a
    temporary `GIT_INDEX_FILE`, `git write-tree`, and `git commit-tree` under
    `refs/impromptu/snapshots/git/<sha256_32hex>/r<n>` without touching `HEAD`,
    `.git/index`, branches, tags, or `git stash`. Repeats with the same
    `snapshot_hash` are idempotent. Read-only repositories fall back to atomic
    sidecar patches under `<state_dir>/git/snapshots/git/<sha256_32hex>/`.
-   **Honest interdiffs**: `diff_provider/interdiff` reports `exact` (same
    `base_rev`), `rebased_3way` (conflict-free `git merge-tree --write-tree`),
    `patch_delta` (`git range-diff` plus per-file patch diff on conflict or
    sidecar patches), or `fallback_raw` (when base objects are unavailable or
    3-way/range-diff is unsupported). Both `merge-tree` and `range-diff` run
    inside an ephemeral bare repository sharing objects via
    `objects/info/alternates` with zero repo/global/system config or attributes,
    so synthetic objects never pollute the repo and untrusted `merge.*.driver`
    or `diff.*.textconv` commands cannot execute.

## RPC & In-Process `Func` Surface

| Method                           | Door      | Summary                       |
| -------------------------------- | --------- | ----------------------------- |
| `diff_provider/describe`         | `read`    | Provider id, `["git"]`, and   |
:                                  :           : caps                          :
| `diff_provider/resolve`          | `read`    | Indexed `ChangeSnapshot`      |
:                                  :           : manifest                      :
| `diff_provider/interdiff`        | `read`    | Interdiff with honest         |
:                                  :           : `InterdiffKind`               :
| `diff_provider/file_diff`        | `read`    | Paginated `FileDiff` hunks    |
:                                  :           : for a path                    :
| `diff_provider/context`          | `read`    | Bounded context lines (`<=    |
:                                  :           : 5,000`)                       :
| `diff_provider/blame`            | `read`    | Porcelain blame spans (`<=    |
:                                  :           : 500`)                         :
| `diff_provider/blob`             | `read`    | Safe MIME/SHA-256 and bounded |
:                                  :           : payload                       :
| `diff_provider/snapshot_capture` | `two_way` | Idempotent isolated snapshot  |
| `git/format_patch_export`        | `read`    | Export commit/range as mbox   |
| `git/format_patch_parse`         | `read`    | Parse `format-patch` mbox     |
:                                  :           : series                        :

`submit`, `merge`, and `abandon` are structurally omitted.

## Subprocess Safety & Configuration (`[plugins.git]`)

All Git calls run via crate-local `process_wrap` helpers (`run_command_pgid` /
`ChildProcessGroup` + `scrub_std_child_env`) with `GIT_TERMINAL_PROMPT=0`,
`LC_ALL=C`, `GIT_LITERAL_PATHSPECS=1`, `GIT_OPTIONAL_LOCKS=0` on reads,
`-c core.quotepath=false`, `-c protocol.file.allow=never`,
`-c core.hooksPath=/dev/null`, `-c core.fsmonitor=false`,
`-c blame.ignoreRevsFile=`, `--no-ext-diff`, `--no-textconv`, and `--` before
pathspecs. Leading `-`, NUL, control characters, `..`, absolute relative-paths,
and symlinks escaping the repository root fail closed.

-   `git_bin` (default `"git"`), `allowed_roots` (default `[]`), `state_dir`
    (optional override), `command_timeout_ms` (default `15000`).
-   `max_manifest_files` (default `10000`), `max_patch_bytes` (default
    `52428800`), `max_blob_bytes` (default `2097152`), `plugin_roots` (default
    `["plugins"]`).
-   `[plugins.git.snapshots]`: `max_snapshots_per_change` (default `50`),
    `retention_days` (default `30`, `0` disables age-based pruning).

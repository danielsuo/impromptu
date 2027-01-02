# `packages/fs/` (`impromptu_fs` / `impromptu-fs`)

Filesystem tools (`read_file`, `edit_file`, `glob`, `grep`) and general
`notify`-backed file watching & hot-reload (`fs_watch`, `fs_unwatch`,
`fs_list_watches`) over `core::rpc`.

## Files

-   `plugin.toml`: Out-of-process manifest declaring `tools`, `events.emit`
    (`fs.changed`), and owned `Store` table `watched_paths`.
-   `src/contract.rs`: Single typed `core::rpc` contract (`RPC_VERSION`,
    `fs_plugin_methods()` / `methods()` matching live `HelloReply.methods` &
    `rpc/methods` 1:1, `fs_host_methods()`, `TOOL_*` / `EVENT_FS_CHANGED` /
    `TABLE_WATCHED_PATHS` constants, and `JsonSchema` tool/result payloads with
    `minLength = 1` / `minimum = 1` bounds synced with `plugin.toml`).
-   `src/backend.rs`, `src/remote.rs`, `src/dry_run.rs`: Pluggable async
    `ReadOperations` trait (`LocalFsBackend` default, plus `ContainerBackend`
    for `docker`/`podman` `exec`/`run` and `RemoteSshBackend` over pure POSIX
    `sh` with `stdin` file streaming, `BatchMode=yes`, `--`, and read-only
    enforcement) and side-effect-free `would_refuse` (`FsDryRunRefusal`,
    `would_refuse_fs_tool_call`) pre-checks.
-   `src/fs.rs`: Path-jailed `read_file`, `edit_file`, `glob`, `grep`, and
    head+tail `50 KB` / `2,000`-line `0o600` temp-file spillover.
-   `src/policy.rs` (with `core/src/tool/guard.rs` and `SearchScopePolicy` in
    `src/fs.rs`): Decoupled `SafeFs` root-jail resolution, credential path
    denylist, sensitive glob checks, and `require_read_before_edit`.
-   `src/watcher.rs`: `notify::RecommendedWatcher` manager, `120ms` debouncer,
    `fs.changed` event emission, and `watched_paths` `Store` table sync.
-   `src/runtime.rs`, `src/lib.rs`, `src/bin/fs.rs`: `Fs` + dual-transport
    `core::plugin::PluginBuilder` (`plugin_builder`), `builtin_plugin_spec`, and
    `impromptu-fs` stdio NDJSON binary.
-   `tests/{fs_test,guard_tests,fs_plugin_test}.rs`: FS tool, security guard,
    watcher debounce/`fs.changed`, and out-of-process `PluginHost` integration
    tests.

# Impromptu Shell Plugin (`packages/shell/` — `impromptu_shell`)

Built-in non-native `core::rpc` plugin (`plugin.toml` + `impromptu-shell`
NDJSON binary) providing local `bash -c` execution (`Shell`), security
guards, bounded spill output, declarative `[tools]` / `[[sources]]`, and
`LoopBreaker` escalation.

-   **`plugin.toml` (`impromptu-shell`)**: Non-native plugin (`consumes =
    ["turn.start", "turn.done", "step.start", "tool.call", "tool.done"]`,
    `emits = ["loop_breaker.escalate"]`) exposing `run_shell_command` and
    `shell_dry_run`, plus config-driven `[[tools]]` / `[tools].paths` drop-ins
    and `[[sources]]` streams.
-   **`Shell` (`src/lib.rs`, `src/backend.rs`, `src/remote.rs`,
    `src/dry_run.rs`, `src/sandbox.rs`)**: Provides `run_shell_command`,
    pluggable async `BashOperations` (`LocalShellBackend` default, plus
    `ContainerBackend` for `docker`/`podman` `exec`/`run` and `RemoteSshBackend`
    with `BatchMode=yes`, `--`, POSIX single-quote escaping, and zero secrets in
    argv), `shell_dry_run` (`would_refuse` policy, workspace-jail, backend, and
    capability pre-checks without spawning shells), and configurable Linux
    namespace (`unshare`) + resource-cap (`prlimit` `RLIMIT_*`) isolation around
    crate-local `run_command_pgid` (`src/local_io.rs`; `IMP_BASHRC` support,
    `HeadTail`
    `0o600` spill output via `src/shell_output.rs`, env scrubbing +
    `env_passthrough`, and credential/kill guards via `src/guard.rs`).
-   **`LoopBreaker` (`src/loop_breaker.rs`)**: Replay-safe failure-streak
    circuit breaker exposing both a standalone
    `LoopBreaker::register(&mut Context)` hook and out-of-process
    `impromptu-shell`
    callbacks with `loop_breaker.escalate` emissions.
-   **Note**: `ToolPolicy` and `GetInput` (`get_input`) live in
    `packages/services/` (`packages/services/src/policy/`,
    `packages/services/src/input.rs`).
-   **`src/runtime.rs` & `src/bin/shell.rs`**: Standalone `impromptu-shell`
    JSON-RPC 2.0 / NDJSON stdio server (`ShellRuntime`, `builtin_plugin_spec`).
-   See `../README.md` for the workspace plugin guide.

//! Pure non-LLM tool ABI traits and wire types (`DoorClass`, `ToolSpec`, `ToolAuthorizer`, zero I/O, zero sibling `core` sub-module imports).

pub mod abi;
pub mod guard;
pub mod remote;
pub mod spawner;
pub mod trust;
pub mod watchdog;

pub use abi::{
    allows_tool_patterns, current_tool_auth_context, evaluate_net_grants, glob_match,
    is_tool_authorized, net_grant_principal_keys, parse_net_scope_pattern, parse_null_default,
    retain_authorized_tools, scope_tool_auth_context, scope_tool_auth_context_sync,
    sort_tool_specs, tool_decl_from_func, tool_spec_from_func, ContextToolExt,
    DefaultTaintAuthorizer, DoorClass, FuncToolExt, NetAccessRequest, NetGrant, NetGrantDecision,
    NetGrantEffect, OutputTurnExt, RolePolicyHook, RoleToolFilter, ToolAuthState, ToolAuthorizer,
    ToolCallAuthGate, ToolInvocation, ToolOutcome, ToolOutputDirective, ToolParts,
    ToolReplaySafety, ToolSpec, TrustedConfig, META_DOOR, META_REPLAY_SAFETY, META_STREAM_COALESCE,
    META_TOOL_SCHEMA, META_UI_RENDERER,
};
pub use guard::{
    ceil_char_boundary, check_sensitive_glob_pattern, extract_shell_clauses, floor_char_boundary,
    fold_lex_path_pure, is_sensitive_filename, line_spans, sensitive_reason,
    strip_home_prefix_pure, tokenize_clause, unquote_word, LexicalPathGuard, PathGuard,
    SpillPolicy, SpillRef, SpillSink,
};
pub use remote::{
    has_ctl_bytes, join_remote_subpath, posix_shell_quote, validate_bin_path, validate_env_key,
    validate_posix_root, validate_safe_target_token, validate_ssh_extra_option, ContainerBackend,
    ContainerTarget, RemoteSpec, RemoteSshSpec, FORBIDDEN_SSH_OPTIONS,
};
pub use spawner::{
    require_child_spawner, ChildError, ChildErrorKind, ChildExit, ChildHandle, ChildOutput,
    ChildPipes, ChildSpawner, ChildSpec, ChildStdio,
};
pub use trust::{
    check_shared_turn_tool_call, check_shared_turn_tool_call_in_ctx, classify_turn_store_trust,
    classify_turn_store_trust_at, cross_store_read_one_way_reason, cross_store_read_source,
    cross_store_read_source_for_outcome, cross_store_read_source_from_value,
    current_tool_call_turn, filter_shared_turn_tool_names_for_specs,
    is_cross_store_one_way_confirmed, is_shared_turn_tool_allowed,
    is_shared_turn_tool_allowed_in_ctx, mark_cross_store_one_way_confirmed,
    merge_cross_store_read_taint, scope_cross_store_one_way_confirmed, scope_tool_call_turn,
    taint_value_is_full, TurnStoreTrust, POLICY_TAINT_STATE_KEY,
    TRUSTED_SHARED_EXECUTION_APPROVAL,
};
pub use watchdog::{
    cursor_is_newer, cursor_is_stale, extract_cursor, extract_idempotency_key, CachePushOutcome,
    FallbackCacheStats, SourceStreamState, SourceWatchdogConfig, WatchdogConfig,
    WatchdogSnapshot, WatchdogTickReport, WatchdogTransition, DEFAULT_FALLBACK_CACHE_CAP,
    DEFAULT_RECONCILE_INTERVAL_MS, DEFAULT_STALL_THRESHOLD_MS,
};


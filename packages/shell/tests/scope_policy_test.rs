//! Behavioral tests for per-Scope `policy:scope:<scope_id>:shell` fail-closed loading,
//! strict host-ceiling intersection, and real `MemoryBackend` + `ScopeToken` enforcement.

use async_trait::async_trait;
use impromptu_core::rpc::RpcErrorCode;
use impromptu_core::state::AttachedBackend;
use impromptu_core::tool::{
    ContextToolExt, DoorClass, NetAccessRequest, NetGrantDecision, ToolAuthState, ToolAuthorizer,
    ToolInvocation,
};
use impromptu_core::{Context, Event, EventQueue, Func, Input, RefFut};
use impromptu_shell::{
    load_shell_scope_policy, shell_scope_policy_node_id, BashExecOutput, BashExecRequest,
    BashOperations, DryRunRefusal, SafeShell, SandboxConfig, ScopeSandboxPolicy, Shell,
    ShellHostCeiling, ShellRuntime, ShellSandbox, ShellScopePolicy, ShellScopePolicyError,
    ShellScopePolicyResolver, DEFAULT_SCOPE_ID, EVENT_TOOL_CALL, MAX_TOOL_OUTPUT_BYTES,
    TOOL_RUN_SHELL_COMMAND, TOOL_SHELL_DRY_RUN, TRUSTED_SCOPE_ID,
};
use impromptu_store::{
    scope_policy_node_id, validate_scope_id, Caller, ClockFn, CommitError, MemoryBackend, Store,
    MAX_SCOPE_ID_LEN,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const BASE_NOW_MS: i64 = 1_700_000_000_000;
const TTL_MS: i64 = 60_000;
const SECRET: [u8; 32] = [0x5a; 32];

fn make_store() -> (Store, Arc<AtomicI64>) {
    let now = Arc::new(AtomicI64::new(BASE_NOW_MS));
    let now_ref = Arc::clone(&now);
    let clock: ClockFn = Arc::new(move || now_ref.load(Ordering::SeqCst));
    let store = Store::from_backend(Arc::new(MemoryBackend::new().with_clock(clock)));
    store.seed_owner("human:alice").unwrap();
    (store, now)
}

fn scopes(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn tool(shell: &Shell, name: &str) -> Func {
    shell
        .tools()
        .into_iter()
        .find(|f| f.name == name)
        .expect("expected shell tool")
}

async fn invoke_with_ctx(
    func: &Func,
    args: Value,
    ctx: Option<Arc<Context>>,
) -> Result<String, String> {
    let mut inp = Input::new(func.name.clone(), Event::new("tool.call", args), 1);
    if let Some(c) = ctx {
        inp = inp.with_ctx(c);
    }
    let out = func.invoke(inp, None).await?;
    Ok(out.as_text().map(str::to_string).unwrap_or_default())
}

async fn dispatch_and_invoke(
    ctx: &mut Context,
    name: &str,
    args: Value,
) -> Result<String, String> {
    if !ctx.has_state() {
        ctx.enable_memory_state();
    }
    let q = EventQueue::default();
    let stop = impromptu_core::CancellationToken::new();
    let payload = json!({ "id": "c1", "name": name, "args": args });
    if let Err((_, reason)) = ctx
        .dispatch_event(Event::new(EVENT_TOOL_CALL, payload), 0, &q, &stop)
        .await
    {
        return Err(reason);
    }
    let results = ctx
        .invoke_tools_checked(
            vec![ToolInvocation {
                id: "c1".into(),
                name: name.into(),
                args,
            }],
            0,
            &q,
            &stop,
        )
        .await
        .expect("not preempted");
    results.into_iter().next().expect("one tool result").output
}

struct RecordingBackend {
    calls: Mutex<Vec<BashExecRequest>>,
    applies_netns: bool,
    stdout: String,
}

impl RecordingBackend {
    fn new(applies_netns: bool) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            applies_netns,
            stdout: "ok\n".into(),
        })
    }

    fn with_stdout(stdout: String) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            applies_netns: true,
            stdout,
        })
    }

    fn take_calls(&self) -> Vec<BashExecRequest> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }

    fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

#[async_trait]
impl BashOperations for RecordingBackend {
    async fn exec(&self, req: BashExecRequest) -> Result<BashExecOutput, String> {
        self.calls.lock().unwrap().push(req);
        Ok(BashExecOutput {
            exit_code: 0,
            stdout: self.stdout.clone(),
            stderr: String::new(),
        })
    }

    fn applies_network_namespace(&self, sandbox: &SandboxConfig) -> bool {
        self.applies_netns && sandbox.network_namespace
    }
}

#[derive(Default)]
struct CountingNetAuthorizer {
    net_calls: AtomicUsize,
}

impl ToolAuthorizer for CountingNetAuthorizer {
    fn filter_tool_names(
        &self,
        _state: &ToolAuthState,
        _doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        None
    }

    fn check_call<'a>(
        &'a self,
        _state: &'a ToolAuthState,
        _call: &'a ToolInvocation,
        _door: DoorClass,
    ) -> RefFut<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn check_net_access<'a>(
        &'a self,
        _ctx: Option<&'a Context>,
        req: &'a NetAccessRequest,
    ) -> RefFut<'a, NetGrantDecision> {
        self.net_calls.fetch_add(1, Ordering::SeqCst);
        let decision = NetGrantDecision {
            lifted: req.can_lift,
            ..NetGrantDecision::default()
        };
        Box::pin(async move { decision })
    }
}

#[derive(Default)]
struct OpaqueCountingSandbox {
    wraps: AtomicUsize,
}

impl ShellSandbox for OpaqueCountingSandbox {
    fn wrap(
        &self,
        program: &str,
        args: &[&str],
    ) -> Result<(String, Vec<String>, Vec<String>), String> {
        self.wraps.fetch_add(1, Ordering::SeqCst);
        Ok((
            program.to_string(),
            args.iter().map(|s| (*s).to_string()).collect(),
            vec!["opaque-hook-applied".into()],
        ))
    }
}

#[test]
fn scope_id_validation_matches_store_contract() {
    assert_eq!(DEFAULT_SCOPE_ID, impromptu_store::DEFAULT_SCOPE_ID);
    let max_len = "a".repeat(MAX_SCOPE_ID_LEN);
    let max_depth = vec!["a"; 16].join("/");
    for valid in [
        "default",
        "proj-a",
        "proj_1.v2",
        "proj-a/sub-1",
        "a/b/c",
        max_len.as_str(),
        max_depth.as_str(),
    ] {
        assert_eq!(validate_scope_id(valid).unwrap(), valid);
        assert_eq!(
            shell_scope_policy_node_id(valid).unwrap(),
            scope_policy_node_id(valid, "shell").unwrap()
        );
    }

    let too_long = "a".repeat(MAX_SCOPE_ID_LEN + 1);
    let too_deep = vec!["a"; 17].join("/");
    for invalid in [
        "",
        " proj-a",
        "proj-a ",
        "Proj-A",
        "a:b",
        "/a",
        "a/",
        "a//b",
        ".",
        "..",
        "a/./b",
        "a/../b",
        "-a",
        "a-",
        "a/-b",
        "a/b-",
        "a b",
        "a$b",
        too_long.as_str(),
        too_deep.as_str(),
    ] {
        assert!(validate_scope_id(invalid).is_err(), "store: {invalid:?}");
        assert!(
            matches!(
                shell_scope_policy_node_id(invalid),
                Err(ShellScopePolicyError::InvalidScopeId { .. })
            ),
            "shell: {invalid:?}"
        );
    }
}

#[tokio::test]
async fn unscoped_and_absent_or_deleted_policy_preserve_host_behavior() {
    let (store, _) = make_store();
    let alice = Caller::human("alice").unwrap();

    // Unscoped (no Store attached) and absent-policy (Store attached) match identically.
    let plain = Shell::default();
    let with_default_store = Shell::default().with_store(store.clone());
    let with_absent_scope = Shell::default()
        .with_store(store.clone())
        .with_scope_id("proj-a");

    let plain_out = invoke_with_ctx(
        &tool(&plain, TOOL_RUN_SHELL_COMMAND),
        json!({"command": "echo unscoped-ok"}),
        None,
    )
    .await
    .unwrap();
    let store_out = invoke_with_ctx(
        &tool(&with_default_store, TOOL_RUN_SHELL_COMMAND),
        json!({"command": "echo unscoped-ok"}),
        None,
    )
    .await
    .unwrap();
    let absent_out = invoke_with_ctx(
        &tool(&with_absent_scope, TOOL_RUN_SHELL_COMMAND),
        json!({"command": "echo unscoped-ok"}),
        None,
    )
    .await
    .unwrap();
    assert_eq!(plain_out, store_out);
    assert_eq!(plain_out, absent_out);
    assert!(plain_out.contains("unscoped-ok"));

    assert_eq!(
        plain.would_refuse("echo hi"),
        with_default_store.would_refuse("echo hi")
    );
    let plain_dry: DryRunRefusal = serde_json::from_str(
        &invoke_with_ctx(
            &tool(&plain, TOOL_SHELL_DRY_RUN),
            json!({"command": "echo hi"}),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    let absent_dry: DryRunRefusal = serde_json::from_str(
        &invoke_with_ctx(
            &tool(&with_default_store, TOOL_SHELL_DRY_RUN),
            json!({"command": "echo hi"}),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(plain_dry, absent_dry);
    assert!(!absent_dry.checks.iter().any(|c| c == "scope_policy"));

    // Default scope_id is "default"; deleting the policy restores host behavior immediately.
    store.create_scope(&alice, "default", "human:alice").unwrap();
    store
        .put_scope_policy(&alice, "default", "shell", json!({"allowed_commands": ["echo"]}))
        .unwrap();
    let sh_default = tool(&with_default_store, TOOL_RUN_SHELL_COMMAND);
    assert!(invoke_with_ctx(&sh_default, json!({"command": "echo ok"}), None)
        .await
        .is_ok());
    let denied = invoke_with_ctx(&sh_default, json!({"command": "printf no"}), None)
        .await
        .unwrap_err();
    assert!(denied.contains("[shell_scope_policy:denied]"), "{denied}");

    store.delete_scope_policy(&alice, "default", "shell").unwrap();
    assert_eq!(load_shell_scope_policy(&store, "default").unwrap(), None);
    let restored = invoke_with_ctx(&sh_default, json!({"command": "printf restored"}), None)
        .await
        .unwrap();
    assert!(restored.contains("restored"));

    // Explicit scope_id without an attached Store fails closed.
    let missing_store = Shell::default().with_scope_id("proj-a");
    let err = invoke_with_ctx(
        &tool(&missing_store, TOOL_RUN_SHELL_COMMAND),
        json!({"command": "echo hi"}),
        None,
    )
    .await
    .unwrap_err();
    assert!(err.contains("[shell_scope_policy:missing_store]"), "{err}");

    // Trusted scope_id without an attached Store also fails closed (valid -> MissingStore,
    // malformed -> InvalidScopeId; null remains unset).
    let mut trusted_no_store = Context::new();
    trusted_no_store.set_trusted(TRUSTED_SCOPE_ID, json!("proj-a"));
    let err = invoke_with_ctx(
        &tool(&plain, TOOL_RUN_SHELL_COMMAND),
        json!({"command": "echo hi"}),
        Some(Arc::new(trusted_no_store)),
    )
    .await
    .unwrap_err();
    assert!(err.contains("[shell_scope_policy:missing_store]"), "{err}");
    for bad in [json!(123), json!(""), json!("a:b"), json!("Proj-A")] {
        let mut bad_no_store = Context::new();
        bad_no_store.set_trusted(TRUSTED_SCOPE_ID, bad.clone());
        let err = invoke_with_ctx(
            &tool(&plain, TOOL_RUN_SHELL_COMMAND),
            json!({"command": "echo hi"}),
            Some(Arc::new(bad_no_store)),
        )
        .await
        .unwrap_err();
        assert!(
            err.contains("[shell_scope_policy:invalid_scope_id]"),
            "bad={bad}: {err}"
        );
    }
    let mut null_scope_ctx = Context::new();
    null_scope_ctx.set_trusted(TRUSTED_SCOPE_ID, Value::Null);
    assert!(invoke_with_ctx(
        &tool(&plain, TOOL_RUN_SHELL_COMMAND),
        json!({"command": "echo null-ok"}),
        Some(Arc::new(null_scope_ctx)),
    )
    .await
    .is_ok());

    // Trusted scope_id selects policy (including via AttachedBackend) and rejects invalid values.
    store.create_scope(&alice, "proj-a", "human:alice").unwrap();
    store
        .put_scope_policy(&alice, "proj-a", "shell", json!({"allowed_commands": ["echo"]}))
        .unwrap();
    let mut ctx = Context::new();
    ctx.extensions
        .insert(AttachedBackend::new("default", store.clone().into(), true));
    ctx.set_trusted(TRUSTED_SCOPE_ID, json!("proj-a"));
    let err = invoke_with_ctx(
        &tool(&plain, TOOL_RUN_SHELL_COMMAND),
        json!({"command": "printf no"}),
        Some(Arc::new(ctx)),
    )
    .await
    .unwrap_err();
    assert!(err.contains("scope 'proj-a'"), "{err}");

    // An empty resolver in ctx.extensions cannot clear Shell's attached Store/scope.
    let mut empty_ext_ctx = Context::new();
    empty_ext_ctx
        .extensions
        .insert(ShellScopePolicyResolver::default());
    let err = invoke_with_ctx(
        &tool(&with_absent_scope, TOOL_RUN_SHELL_COMMAND),
        json!({"command": "printf no"}),
        Some(Arc::new(empty_ext_ctx)),
    )
    .await
    .unwrap_err();
    assert!(err.contains("scope 'proj-a'"), "{err}");

    for bad_trusted in [json!(""), json!("a:b"), json!("Proj-A"), json!(" proj-a"), json!(123)] {
        let mut bad_ctx = Context::new();
        bad_ctx.set_trusted(TRUSTED_SCOPE_ID, bad_trusted.clone());
        let err = invoke_with_ctx(
            &sh_default,
            json!({"command": "echo hi"}),
            Some(Arc::new(bad_ctx)),
        )
        .await
        .unwrap_err();
        assert!(
            err.contains("[shell_scope_policy:invalid_scope_id]"),
            "bad={bad_trusted}: {err}"
        );
    }
}

#[tokio::test]
async fn malformed_json_and_invalid_rules_fail_closed() {
    assert!(matches!(
        ShellScopePolicy::from_json_str("{not valid json"),
        Err(ShellScopePolicyError::MalformedPolicy { .. })
    ));

    let (store, _) = make_store();
    let alice = Caller::human("alice").unwrap();
    store.create_scope(&alice, "proj-a", "human:alice").unwrap();

    let backend = RecordingBackend::new(true);
    let shell = Shell::default()
        .with_backend(backend.clone())
        .with_store(store.clone())
        .with_scope_id("proj-a");
    let sh = tool(&shell, TOOL_RUN_SHELL_COMMAND);
    let dry = tool(&shell, TOOL_SHELL_DRY_RUN);

    let malformed_bodies = vec![
        json!(null),
        json!([]),
        json!("cargo"),
        json!(42),
        json!(true),
        json!({"allow_all": true}),
        json!({"denied_regex": ["rm.*"]}),
        json!({"sandbox": {"disable_all": true}}),
        json!({"allowed_commands": "cargo"}),
        json!({"allowed_commands": [null]}),
        json!({"denied_commands": null}),
        json!({"denied_prefixes": "rm"}),
        json!({"max_timeout_secs": "5"}),
        json!({"max_timeout_secs": -1}),
        json!({"allow_network": "false"}),
        json!({"allowed_roots": [123]}),
    ];
    for body in malformed_bodies {
        store
            .put_scope_policy(&alice, "proj-a", "shell", body.clone())
            .unwrap();
        assert!(
            matches!(
                load_shell_scope_policy(&store, "proj-a"),
                Err(ShellScopePolicyError::MalformedPolicy { .. })
            ),
            "expected MalformedPolicy for {body}"
        );
        let err = invoke_with_ctx(&sh, json!({"command": "echo hi"}), None)
            .await
            .unwrap_err();
        assert!(
            err.contains("[shell_scope_policy:malformed_policy]"),
            "body={body}: {err}"
        );
        let refusal: DryRunRefusal = serde_json::from_str(
            &invoke_with_ctx(&dry, json!({"command": "echo hi"}), None)
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(refusal.refused, "dry-run must refuse {body}");
    }

    let mut invalid_rules = vec![
        json!({"max_timeout_secs": 0}),
        json!({"max_output_bytes": 0}),
        json!({"sandbox": {"require_network_namespace": true, "network_namespace": false}}),
        json!({"allow_network": false, "sandbox": {"network_namespace": false}}),
        json!({"sandbox": {"max_open_files": 0}}),
        json!({"sandbox": {"max_memory_bytes": 0}}),
        json!({"sandbox": {"max_cpu_secs": 0}}),
    ];
    for bad_cmd in [
        "",
        "  ",
        "git status",
        "cargo*",
        "[a-z]+",
        "rm;ls",
        "./cargo",
        "/usr/bin/",
        "/usr/../bin/git",
        "..",
        "rm\0",
    ] {
        invalid_rules.push(json!({"allowed_commands": [bad_cmd]}));
        invalid_rules.push(json!({"denied_commands": [bad_cmd]}));
    }
    for bad_prefix in [
        "",
        "   ",
        " git",
        "git ",
        "git  status",
        "git\tstatus",
        "git\nstatus",
        "git status; rm",
        "git status &",
        "git $(id)",
        "git *",
        "[invalid",
        "git \"unclosed",
    ] {
        invalid_rules.push(json!({"allowed_prefixes": [bad_prefix]}));
        invalid_rules.push(json!({"denied_prefixes": [bad_prefix]}));
    }
    for bad_root in [
        "",
        " /tmp",
        "relative/dir",
        "./dir",
        "~/dir",
        "/work/../etc",
        "/work/./sub",
        "/work/*",
        "/work\0",
    ] {
        invalid_rules.push(json!({"allowed_roots": [bad_root]}));
    }
    for body in invalid_rules {
        store
            .put_scope_policy(&alice, "proj-a", "shell", body.clone())
            .unwrap();
        assert!(
            matches!(
                load_shell_scope_policy(&store, "proj-a"),
                Err(ShellScopePolicyError::InvalidRule { .. })
            ),
            "expected InvalidRule for {body}"
        );
        let err = invoke_with_ctx(&sh, json!({"command": "echo hi"}), None)
            .await
            .unwrap_err();
        assert!(
            err.contains("[shell_scope_policy:invalid_rule]"),
            "body={body}: {err}"
        );
    }

    // Explicit empty allowlists deny ALL commands (unlike omitted fields).
    for empty_allow in [
        json!({"allowed_commands": []}),
        json!({"allowed_prefixes": []}),
        json!({"allowed_roots": []}),
    ] {
        store
            .put_scope_policy(&alice, "proj-a", "shell", empty_allow.clone())
            .unwrap();
        for cmd in ["echo hi", "FOO=1"] {
            let err = invoke_with_ctx(&sh, json!({"command": cmd}), None)
                .await
                .unwrap_err();
            assert!(
                err.contains("[shell_scope_policy:denied]"),
                "policy={empty_allow} cmd={cmd}: {err}"
            );
        }
    }
    assert_eq!(backend.call_count(), 0, "no refused command may execute");

    // Empty object `{}` is valid and adds no restriction on top of the host ceiling.
    store
        .put_scope_policy(&alice, "proj-a", "shell", json!({}))
        .unwrap();
    invoke_with_ctx(&sh, json!({"command": "echo hi"}), None)
        .await
        .unwrap();
    assert_eq!(backend.call_count(), 1);
}

#[tokio::test]
async fn command_and_prefix_intersection_is_deny_wins_and_never_widens() {
    let (store, _) = make_store();
    let alice = Caller::human("alice").unwrap();
    store.create_scope(&alice, "proj-a", "human:alice").unwrap();

    let backend = RecordingBackend::new(true);
    let shell = Shell::default()
        .with_backend(backend.clone())
        .with_store(store.clone())
        .with_scope_id("proj-a");
    let sh = tool(&shell, TOOL_RUN_SHELL_COMMAND);

    // Host forbids `rm -rf`; scope claiming `allowed_commands: ["rm", "echo"]` cannot widen it.
    store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({"allowed_commands": ["rm", "echo"]}),
        )
        .unwrap();
    let mut host_deny_ctx = Context::new();
    shell.register(&mut host_deny_ctx);
    SafeShell::default()
        .with_deny_prefixes(["rm -rf"])
        .register(&mut host_deny_ctx)
        .unwrap();
    assert!(dispatch_and_invoke(
        &mut host_deny_ctx,
        TOOL_RUN_SHELL_COMMAND,
        json!({"command": "rm -rf /tmp/x"}),
    )
    .await
    .is_err());
    let host_deny_arc = Arc::new(host_deny_ctx);
    // Direct tool invocation (skipping tool.call dispatch) still enforces host ceiling.
    assert!(invoke_with_ctx(
        &sh,
        json!({"command": "rm -rf /tmp/x"}),
        Some(Arc::clone(&host_deny_arc)),
    )
    .await
    .is_err());
    assert!(invoke_with_ctx(
        &sh,
        json!({"command": "git status"}),
        Some(Arc::clone(&host_deny_arc)),
    )
    .await
    .is_err());
    assert_eq!(backend.call_count(), 0);
    invoke_with_ctx(
        &sh,
        json!({"command": "echo PATH=foo"}),
        Some(host_deny_arc),
    )
    .await
    .unwrap();
    assert_eq!(backend.take_calls().len(), 1);

    // Host allows `cargo` & `git`; scope narrows to `cargo` only.
    store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({"allowed_commands": ["cargo"]}),
        )
        .unwrap();
    let mut host_allow_ctx = Context::new();
    SafeShell::default()
        .with_allow_prefixes(["cargo", "git"])
        .register(&mut host_allow_ctx)
        .unwrap();
    let host_allow_arc = Arc::new(host_allow_ctx);
    for allowed in ["cargo --version", "RUST_BACKTRACE=1 cargo test"] {
        invoke_with_ctx(
            &sh,
            json!({"command": allowed}),
            Some(Arc::clone(&host_allow_arc)),
        )
        .await
        .unwrap_or_else(|e| panic!("expected '{allowed}' allowed: {e}"));
    }
    assert_eq!(backend.take_calls().len(), 2);

    for blocked in [
        "git status",
        "cargo && git status",
        "cargo $(git status)",
        "cargo & git status",
        "(git status)",
        "sudo cargo",
        "./cargo",
        "/tmp/evil/cargo",
        "cargo/evil",
        "PATH=/tmp/evil cargo",
        "PATH=/tmp/evil; cargo",
        "env LD_PRELOAD=/tmp/x.so cargo",
        "PATH+=/tmp/evil cargo",
    ] {
        assert!(
            invoke_with_ctx(
                &sh,
                json!({"command": blocked}),
                Some(Arc::clone(&host_allow_arc)),
            )
            .await
            .is_err(),
            "must block '{blocked}'"
        );
    }
    assert_eq!(backend.call_count(), 0);

    // Host allows only `cargo test`; scope allowing `cargo` cannot widen to `cargo build`.
    let mut narrow_host_ctx = Context::new();
    SafeShell::default()
        .with_allow_prefixes(["cargo test"])
        .register(&mut narrow_host_ctx)
        .unwrap();
    let narrow_host_arc = Arc::new(narrow_host_ctx);
    assert!(invoke_with_ctx(
        &sh,
        json!({"command": "cargo build"}),
        Some(Arc::clone(&narrow_host_arc)),
    )
    .await
    .is_err());
    invoke_with_ctx(
        &sh,
        json!({"command": "cargo test --lib"}),
        Some(narrow_host_arc),
    )
    .await
    .unwrap();
    assert_eq!(backend.take_calls().len(), 1);

    // Disjoint host/scope allowlists deny everything (never collapse to empty allow-all).
    store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({"allowed_prefixes": ["git"]}),
        )
        .unwrap();
    let mut cargo_only_ctx = Context::new();
    SafeShell::default()
        .with_allow_prefixes(["cargo"])
        .register(&mut cargo_only_ctx)
        .unwrap();
    let cargo_only_arc = Arc::new(cargo_only_ctx);
    for cmd in ["cargo test", "git status", "echo hi"] {
        assert!(
            invoke_with_ctx(
                &sh,
                json!({"command": cmd}),
                Some(Arc::clone(&cargo_only_arc)),
            )
            .await
            .is_err(),
            "disjoint allowlist must block '{cmd}'"
        );
    }

    // Single-token allowed_prefixes rejects `cargo/evil`; multi-token allows path suffix.
    store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({"allowed_prefixes": ["cargo", "cat /work/proj"]}),
        )
        .unwrap();
    assert!(invoke_with_ctx(&sh, json!({"command": "cargo/evil"}), None)
        .await
        .is_err());
    invoke_with_ctx(&sh, json!({"command": "cat /work/proj/a.txt"}), None)
        .await
        .unwrap();
    assert_eq!(backend.take_calls().len(), 1);

    // Deny-wins over scope allowlist, plus wrapper/path/quote normalization on denies.
    store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({
                "allowed_commands": ["git", "echo"],
                "denied_commands": ["git"],
            }),
        )
        .unwrap();
    assert!(invoke_with_ctx(&sh, json!({"command": "git status"}), None)
        .await
        .is_err());

    store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({
                "denied_commands": ["rm", "/usr/bin/dd"],
                "denied_prefixes": ["chmod -R", "/usr/bin/chown -R"],
            }),
        )
        .unwrap();
    for evil in [
        "rm x",
        "/bin/rm x",
        "sudo -u root /bin/rm x",
        "\\rm x",
        "'rm' x",
        "rm>out",
        "/usr/bin/../bin/dd if=/dev/zero",
        "/../usr/bin/dd if=/dev/zero",
        "chmod -R 777 /tmp/x",
        "chmod   -R 777 /tmp/x",
        "chmod -R>out",
        "chmod > out -R /tmp/x",
        "/bin/chmod -R 777 /tmp/x",
        "sudo /bin/chmod '-R' 777 /tmp/x",
        "/../usr/bin/chown -R root /tmp/x",
        "FOO=1>./out rm -rf /tmp/x",
        ">./out rm -rf /tmp/x",
        "/usr/bin/env rm -rf /tmp/x",
        "env FOO=1 >out BAR=2 rm -rf /tmp/x",
        "env -S'rm\\_-rf\\_/tmp/x'",
        "env >out -S'rm\\_-rf\\_/tmp/x'",
        "sudo -u root env -S'rm\\_-rf\\_/tmp/x'",
        "sudo FOO=\"a b\" rm -rf /tmp/x",
    ] {
        assert!(
            invoke_with_ctx(&sh, json!({"command": evil}), None)
                .await
                .is_err(),
            "deny rule must block '{evil}'"
        );
    }
    assert_eq!(backend.call_count(), 0);
}

#[tokio::test]
async fn quote_aware_wrapper_parsing_blocks_smuggling_and_preserves_utf8() {
    let (store, _) = make_store();
    let alice = Caller::human("alice").unwrap();
    store.create_scope(&alice, "proj-a", "human:alice").unwrap();

    let backend = RecordingBackend::new(true);
    let shell = Shell::default()
        .with_backend(backend.clone())
        .with_store(store.clone())
        .with_scope_id("proj-a");
    let sh = tool(&shell, TOOL_RUN_SHELL_COMMAND);

    // Allowlist-only and combined allow+deny policies block all four wrapper bypass classes.
    for policy in [
        json!({"allowed_commands": ["cargo"]}),
        json!({"allowed_prefixes": ["cargo test"]}),
        json!({
            "allowed_commands": ["cargo"],
            "denied_commands": ["env", "rm", "echo"],
        }),
    ] {
        store
            .put_scope_policy(&alice, "proj-a", "shell", policy.clone())
            .unwrap();
        for evil in [
            // 1. Quoted env-assignment splitting.
            r#"FOO="a cargo b" echo pwned"#,
            r#"FOO="a cargo test b" rm -rf /tmp/x"#,
            r#"FOO="a cargo b" PATH=/tmp/evil cargo test"#,
            r#"env "PATH=/tmp/evil" cargo test"#,
            r#"env 'LD_PRELOAD=/tmp/x.so' cargo test"#,
            r#"env 'BASH_FUNC_cargo%%=() { id; }' cargo test"#,
            r#"env -- PATH=/tmp/evil cargo test"#,
            // 2. env -S / --split-string / --argv0 / abbreviated long-flag smuggling.
            r#"env -S'echo\_pwned'"#,
            r#"env -iS'echo\_pwned'"#,
            r#"env --split-string=id"#,
            r#"env --split=id"#,
            r#"env -S'rm\_-rf\_/tmp/x'"#,
            r#"env --split-string=PATH=/tmp/evil cargo test"#,
            r#"env --argv0=cargo rm"#,
            r#"env -a cargo rm"#,
            r#"env -- -S"#,
            // 3. Path-qualified wrapper binaries.
            "./env cargo test",
            "/tmp/evil/env cargo test",
            "./env",
            "/tmp/evil/timeout 5 cargo test",
            "./command cargo test",
            "./builtin cargo test",
            "./nohup cargo test",
            "./nice cargo test",
            "./time cargo test",
            // 4. Bare/flag-only wrappers and assignments with attached redirections.
            "env",
            "env -0",
            "env FOO=1",
            "FOO=1 env",
            "timeout 5",
            "FOO=1>./out",
            "FOO=1>./out cargo test",
            "env time -o /tmp/x cargo test",
        ] {
            assert!(
                invoke_with_ctx(&sh, json!({"command": evil}), None)
                    .await
                    .is_err(),
                "policy={policy} must block '{evil}'"
            );
        }
    }

    // Deny-only policy also blocks bare/flag-only `env` and quoted-assignment smuggling.
    store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({"denied_commands": ["env", "rm", "echo"]}),
        )
        .unwrap();
    for evil in [
        "env",
        "env -0",
        "FOO=1 env",
        "nice env cargo",
        r#"FOO="a cargo b" echo pwned"#,
        r#"FOO="a cargo test b" rm -rf /tmp/x"#,
        r#"env -S'echo\_pwned'"#,
    ] {
        assert!(
            invoke_with_ctx(&sh, json!({"command": evil}), None)
                .await
                .is_err(),
            "deny-only policy must block '{evil}'"
        );
    }
    assert_eq!(backend.call_count(), 0);

    // Legitimate quoted assignments, pure assignments, safe env flags, and UTF-8 still pass.
    store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({"allowed_commands": ["cargo"]}),
        )
        .unwrap();
    for good in [
        "FOO=1",
        r#"FOO="hello world" cargo test"#,
        r#"FOO="a>b" cargo test"#,
        r#"FOO="café" cargo test -- --nocapture"#,
        r#"FOO=\é cargo test"#,
        "env -uSOME_VAR cargo test",
        "env -u FOO -i -- cargo test",
        "timeout -k 2 5 cargo test",
        "time -p cargo test",
    ] {
        invoke_with_ctx(&sh, json!({"command": good}), None)
            .await
            .unwrap_or_else(|e| panic!("expected '{good}' allowed: {e}"));
    }
    assert_eq!(backend.take_calls().len(), 9);
}

#[tokio::test]
async fn ansi_c_quoting_and_wrapper_edge_cases_fail_closed_in_scope_policy() {
    let (store, _) = make_store();
    let alice = Caller::human("alice").unwrap();
    store.create_scope(&alice, "proj-a", "human:alice").unwrap();

    let backend = RecordingBackend::new(true);
    let shell = Shell::default()
        .with_backend(backend.clone())
        .with_store(store.clone())
        .with_scope_id("proj-a");
    let sh = tool(&shell, TOOL_RUN_SHELL_COMMAND);

    let evil_cases = [
        // Both ANSI-C `$'...'` bypass repros plus `\\'`, `\c`, `$$` parity, `\$`, and `$(...)`.
        r"true $'a\''; echo pwned; true \'",
        r"FOO=$'a\' cargo ' BAR=a\' echo pwned",
        r"true $'a\\'; echo pwned",
        r"true $'a\\'; echo pwned; true '",
        r"true $'\c'; echo pwned",
        r"true $'\c\\'; echo pwned",
        r"true $$'a\'; echo pwned; true # '",
        r"true $$$'a\''; echo pwned; true \'",
        r"true \$'a\'; echo pwned; true # '",
        r"true $(true $'a\''); echo pwned; true \'",
        r"true $(true $'a\')'); echo pwned",
        r#"true "$'$(rm -rf /)'""#,
        r#"true $"$(rm -rf /)""#,
        // ANSI-C encoded commands, NUL truncation, locale `$"..."`, and `&>` redirection.
        r"$'\x72\x6d' x",
        r"$'\162\155' x",
        r"$'\562\555' x",
        r"$'\u0072\U0000006d' x",
        r"$'rm\x00ignored' x",
        r#"$"rm" x"#,
        "rm&>out",
        // Unclosed ANSI-C and POSIX single quotes fail closed.
        r"true $'abc",
        r"true $'a\'",
        r"true $'a\\\'",
        r"true $'\c\'",
        r"true 'a\''",
        // Wrapper/assignment/redirection deny-only edge cases.
        "time FOO=1 rm",
        "time -p FOO=1 rm",
        "time -- FOO=1 rm",
        "time -p -- FOO=1 rm",
        "time ! FOO=1 rm",
        "time time FOO=1 rm",
        "time >out FOO=1 rm",
        "env -u >out FOO rm",
        "env -u > out FOO rm",
        "env -u >out 2>err FOO rm",
        "env -u FOO> out rm",
        "env -u> out FOO> out2 rm",
        "env -u >a> out FOO rm",
        "env $'-\\x53rm'",
        "sudo -u >out root rm",
        "sudo -nu root rm",
        "exec -la fake rm",
        "timeout 5> out rm",
        "timeout 5> out 1 rm",
        "timeout -- 5> out rm",
        "timeout -- 5> out 1 rm",
        "timeout 5s> out rm",
        "timeout .5> out rm",
        "timeout '5'> out rm",
        "timeout 5&> out rm",
        "timeout 5s&> out rm",
        "timeout -- 5s> out rm",
        "timeout inf rm",
        "timeout +1 rm",
        "timeout -vk 1 2 rm",
        "timeout -vk1 2 rm",
        "timeout -vs TERM 2 rm",
        "timeout -vsTERM 2 rm",
        "timeout -fk 1 2 rm",
        "timeout -vpk 1 2 rm",
        "timeout -vk >out 1 >err 2 rm",
        "timeout --kill 1 2 rm",
        "timeout --sig TERM 2 rm",
        "/usr/bin/time -vo /tmp/x rm",
        "env -C/outside rm",
        r#"FOO="$(true " cargo ")" rm -rf /tmp/x"#,
        // Command/process substitutions with inner quotes must not mask trailing redirections.
        r#"FOO="$(true '"')"> true echo pwned"#,
        r#"FOO="`true '"'`"> true echo pwned"#,
        r#"FOO="$(true '"')"> out rm -rf /tmp/x"#,
        r#"FOO="`true '"'`"> out rm -rf /tmp/x"#,
        r#"FOO="$(true '"')"< /dev/null echo pwned"#,
        r#"FOO="`true '"'`"< /dev/null echo pwned"#,
        "FOO=<(true a b) echo pwned",
        "FOO=1<(true a b) echo pwned",
        "FOO=1>(true a b) echo pwned",
        "FOO=<(true a b)> out rm -rf /tmp/x",
        "env -u <(true a b) rm",
        // Compound bash array-assignment prefixes and subscripted assignments.
        "FOO=(a cargo b) echo pwned",
        "FOO+=(a cargo b) echo pwned",
        "FOO=([0]=a cargo) echo pwned",
        "FOO=(a cargo b)< /dev/null echo pwned",
        r#"FOO=(a "$(true '"')")> true echo pwned"#,
        "FOO=(a\ncargo\nb) echo pwned",
        "FOO=(a # )\ncargo) echo pwned",
        "time FOO=(a cargo b) echo pwned",
        "FOO[0]=a echo pwned",
        "FOO[0]=(a cargo b) echo pwned",
        // `time` and `!` keywords with immediately attached redirections, plus `time (rm)`.
        "time>out FOO=1 rm",
        "time</dev/null FOO=1 echo pwned",
        "time< /dev/null FOO=1 echo pwned",
        "time -p</dev/null FOO=1 echo pwned",
        "time --</dev/null FOO=1 echo pwned",
        "time !</dev/null FOO=1 echo pwned",
        "time !< /dev/null FOO=1 echo pwned",
        "time (rm)",
        // Line continuations splitting `$'`, `$(`, `$"`, `$$`, `<(`, keywords, or assignments.
        "true $\\\n'a\\''; echo pwned; true \\'",
        "true $\\\n\\\n'a\\''; echo pwned; true \\'",
        "true $\\\n(echo pwned)",
        "true \"$\\\n(echo pwned)\"",
        "true $\\\n$'a\\'; echo pwned; true # '",
        "$\\\n\"rm\" x",
        "true <\\\n(rm -rf /tmp/x)",
        "true # foo\\\necho pwned",
        "true a\\\\\necho pwned",
        "ti\\\nme FOO=1 rm",
        "FO\\\nO=1 rm",
        "true `true $\\\n'a\\''; echo pwned; true \\'`",
        // Abbreviated `nice` GNU long options.
        "nice --adj 5 rm",
        "nice --a 5 rm",
    ];

    for policy in [
        json!({"allowed_commands": ["true", "cargo"]}),
        json!({"allowed_prefixes": ["true", "cargo"]}),
        json!({"denied_commands": ["echo", "rm"]}),
        json!({"denied_prefixes": ["echo", "rm"]}),
    ] {
        store
            .put_scope_policy(&alice, "proj-a", "shell", policy.clone())
            .unwrap();
        for evil in evil_cases {
            assert!(
                invoke_with_ctx(&sh, json!({"command": evil}), None)
                    .await
                    .is_err(),
                "policy={policy} must block '{evil}'"
            );
        }
    }

    // Chained redirections in trailing tokens still match `denied_prefixes`.
    store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({"denied_prefixes": ["chmod -R"]}),
        )
        .unwrap();
    for evil in [
        "chmod >a> out -R /tmp/x",
        "chmod > out> out2 -R /tmp/x",
        "chmod -R&>out",
        r"chmod $'-\x52' /tmp/x",
    ] {
        assert!(
            invoke_with_ctx(&sh, json!({"command": evil}), None)
                .await
                .is_err(),
            "denied_prefixes must block '{evil}'"
        );
    }

    // Allowlist also rejects ANSI-C hijack env keys and `time PATH=...`.
    store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({"allowed_commands": ["echo", "cargo"], "denied_commands": ["rm"]}),
        )
        .unwrap();
    for evil in [
        "time PATH=/tmp/evil cargo test",
        "time FOO=1",
        r"env $'\x50ATH=/tmp/evil' cargo test",
        r"env $'LD_PRELOAD=/tmp/x.so' cargo test",
        "timeout 5s> out cargo test",
        "env -u >out FOO cargo test",
        r#"FOO="$(echo '"')">./out"#,
        r#"FOO="`echo '"'`">./out"#,
        "FOO=(a b)>./out",
        "PATH=(/tmp/evil) cargo test",
        "FOO[0]=a cargo test",
    ] {
        assert!(
            invoke_with_ctx(&sh, json!({"command": evil}), None)
                .await
                .is_err(),
            "allowlist must block '{evil}'"
        );
    }
    assert_eq!(backend.call_count(), 0);

    // Valid POSIX single-quoted strings, ANSI-C strings, and benign wrapper forms pass.
    let good_cases = [
        r"echo $'hello\nworld'",
        r"echo $'a\''",
        r"echo $'a\\'",
        r"echo $'a\\\''",
        r"echo $'$(rm -rf /)'",
        r"echo 'a\'",
        r"echo 'a'\''b'",
        r"echo $$'a\'",
        r"echo $$$'a\''",
        r"echo \$'a\'",
        r#"echo "$'a\''""#,
        r"echo $(echo $'a\')')",
        r"FOO=$'a\'>b' cargo test",
        "time FOO=1 cargo test",
        "time -p FOO=1 cargo test",
        "timeout -vk 1 2 cargo test",
        "timeout -vk1 2 cargo test",
        "timeout -vs TERM 2 cargo test",
        "timeout --kill-after=1 2 cargo test",
        "FOO=(a b)",
        "FOO=(a b) cargo test",
        "echo $'a\\\nb'",
        "echo $\\\n$'a\\'",
        "nice -n 5 cargo test",
        "nice -n5 cargo test",
        "nice -10 cargo test",
        "nice -+5 cargo test",
        "nice --5 cargo test",
        "nice --adjustment=5 cargo test",
    ];
    for good in good_cases {
        invoke_with_ctx(&sh, json!({"command": good}), None)
            .await
            .unwrap_or_else(|e| panic!("expected '{good}' allowed: {e}"));
    }
    assert_eq!(backend.take_calls().len(), good_cases.len());

    // Attached `env -C<path>` and ANSI-C encoded paths are enforced against `allowed_roots`
    // even when no command allow/deny rules are configured.
    let tmp = tempfile::tempdir().unwrap();
    let sub = tmp.path().join("proj").join("sub");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, sub.join("link")).unwrap();
        std::os::unix::fs::symlink(&outside, sub.join("my link")).unwrap();
    }
    let canon_sub = std::fs::canonicalize(&sub).unwrap();
    let canon_outside = std::fs::canonicalize(&outside).unwrap();
    store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({"allowed_roots": [canon_sub.to_string_lossy()]}),
        )
        .unwrap();
    let rooted_shell = Shell::in_dir(&canon_sub)
        .with_backend(backend.clone())
        .with_store(store)
        .with_scope_id("proj-a");
    let rooted_sh = tool(&rooted_shell, TOOL_RUN_SHELL_COMMAND);

    let outside_str = canon_outside.to_string_lossy();
    let outside_no_slash = outside_str.trim_start_matches('/');
    let mut bad_paths = vec![
        "env -C/outside pwd".to_string(),
        format!("env -C{outside_str} pwd"),
        format!("env -iC{outside_str} pwd"),
        format!("env -ivC{outside_str} pwd"),
        format!("env -0C{outside_str} pwd"),
        format!("env -C'{outside_str}' pwd"),
        format!("env -C$'\\x2f{outside_no_slash}' pwd"),
        format!("env $'-C{outside_str}' pwd"),
        format!("env --chdir={outside_str} pwd"),
        format!("env --chdir {outside_str} pwd"),
        format!("cat $'{outside_str}/secret.txt'"),
        format!("cat $'\\x2f{outside_no_slash}/secret.txt'"),
        "env -C.. pwd".to_string(),
        "env -C../outside pwd".to_string(),
        "env -C$HOME pwd".to_string(),
        r#"bash -c "env -C/outside pwd""#.to_string(),
        r#"bash -c "env $'-C/outside' pwd""#.to_string(),
        "env -C\\\n/outside pwd".to_string(),
        format!("cat $\\\n'\\x2f{outside_no_slash}/secret.txt'"),
    ];
    #[cfg(unix)]
    {
        bad_paths.push("env -Clink pwd".to_string());
        bad_paths.push(r#"env -C"my link" pwd"#.to_string());
    }
    for evil in &bad_paths {
        assert!(
            invoke_with_ctx(&rooted_sh, json!({"command": evil}), None)
                .await
                .is_err(),
            "allowed_roots must block '{evil}'"
        );
    }
    assert_eq!(backend.call_count(), 0);

    let good_paths = [
        "env -C. pwd".to_string(),
        format!("env -C{} pwd", canon_sub.display()),
        "env -uC/outside pwd".to_string(),
        r"echo $'hello\nworld'".to_string(),
    ];
    for good in &good_paths {
        invoke_with_ctx(&rooted_sh, json!({"command": good}), None)
            .await
            .unwrap_or_else(|e| panic!("expected '{good}' allowed: {e}"));
    }
    assert_eq!(backend.take_calls().len(), good_paths.len());
}

#[tokio::test]
async fn allowed_roots_intersects_with_host_jail_and_blocks_symlink_escapes() {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("proj");
    let sub = proj.join("sub");
    let outside = tmp.path().join("outside");
    let outside_nested = outside.join("nested");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(&outside_nested).unwrap();
    std::fs::write(proj.join("secret.txt"), "proj-secret").unwrap();
    std::fs::write(sub.join("ok.txt"), "sub-ok").unwrap();
    std::fs::write(outside.join("secret.txt"), "outside-secret").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(outside.join("secret.txt"), sub.join("escape")).unwrap();
        std::os::unix::fs::symlink(outside.join("newfile.txt"), sub.join("dangling")).unwrap();
        std::os::unix::fs::symlink(&outside_nested, sub.join("link")).unwrap();
        std::os::unix::fs::symlink("../newfile.txt", outside_nested.join("dangling")).unwrap();
        std::os::unix::fs::symlink(&outside, proj.join("link_to_outside")).unwrap();
    }
    let canon_proj = std::fs::canonicalize(&proj).unwrap();
    let canon_sub = std::fs::canonicalize(&sub).unwrap();
    let canon_outside = std::fs::canonicalize(&outside).unwrap();

    // Host jailed to `proj`; scope claiming `allowed_roots: ["/"]` clamps to `proj`.
    let wide = ShellScopePolicy::from_value(&json!({"allowed_roots": ["/"]})).unwrap();
    let host_ceiling = ShellHostCeiling {
        safe_shell: Some(SafeShell::in_dir(&canon_proj).with_workspace_jail(true)),
        ..Default::default()
    };
    let eff = wide.intersect("proj-a", &host_ceiling).unwrap();
    assert_eq!(eff.effective_roots().unwrap(), Some(vec![canon_proj.clone()]));
    assert!(eff.check_command("pwd", Some(&canon_outside)).is_err());

    let (store, _) = make_store();
    let alice = Caller::human("alice").unwrap();
    store.create_scope(&alice, "proj-a", "human:alice").unwrap();
    store
        .put_scope_policy(&alice, "proj-a", "shell", json!({"allowed_roots": ["/"]}))
        .unwrap();

    let shell = Shell::in_dir(&canon_proj)
        .with_workspace_jail(true)
        .with_store(store.clone())
        .with_scope_id("proj-a");
    let sh = tool(&shell, TOOL_RUN_SHELL_COMMAND);

    let make_jailed_ctx = |spawn_cwd: Option<&std::path::Path>| {
        let mut ctx = Context::new();
        SafeShell::in_dir(&canon_proj)
            .with_workspace_jail(true)
            .register(&mut ctx)
            .unwrap();
        if let Some(dir) = spawn_cwd {
            ctx.set_trusted("spawn_cwd", json!(dir.to_string_lossy()));
        }
        Arc::new(ctx)
    };

    assert!(invoke_with_ctx(
        &sh,
        json!({"command": "pwd"}),
        Some(make_jailed_ctx(Some(&canon_outside))),
    )
    .await
    .is_err());
    assert!(invoke_with_ctx(
        &sh,
        json!({"command": "pwd"}),
        Some(make_jailed_ctx(Some(std::path::Path::new("/")))),
    )
    .await
    .is_err());
    assert!(invoke_with_ctx(
        &sh,
        json!({"command": format!("cat {}", canon_outside.join("secret.txt").display())}),
        Some(make_jailed_ctx(None)),
    )
    .await
    .is_err());
    assert!(invoke_with_ctx(
        &sh,
        json!({"command": "cat ../outside/secret.txt"}),
        Some(make_jailed_ctx(None)),
    )
    .await
    .is_err());

    // Even without SafeShell installed, Shell::with_workspace_jail(true) cannot be widened.
    let mut no_safeshell_ctx = Context::new();
    no_safeshell_ctx.set_trusted("spawn_cwd", json!(canon_outside.to_string_lossy()));
    assert!(invoke_with_ctx(
        &sh,
        json!({"command": "pwd"}),
        Some(Arc::new(no_safeshell_ctx)),
    )
    .await
    .is_err());

    let pwd_out = invoke_with_ctx(&sh, json!({"command": "pwd"}), Some(make_jailed_ctx(None)))
        .await
        .unwrap();
    assert!(pwd_out.contains(&canon_proj.to_string_lossy().to_string()), "{pwd_out}");

    // Scope narrows host `proj` down to `proj/sub`.
    store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({"allowed_roots": [canon_sub.to_string_lossy()]}),
        )
        .unwrap();
    assert!(invoke_with_ctx(&sh, json!({"command": "pwd"}), Some(make_jailed_ctx(None)))
        .await
        .is_err());
    assert!(invoke_with_ctx(
        &sh,
        json!({"command": "cat ../secret.txt"}),
        Some(make_jailed_ctx(Some(&canon_sub))),
    )
    .await
    .is_err());
    #[cfg(unix)]
    {
        for evil in [
            "cat ./escape",
            "cat escape",
            "echo hi > ./dangling",
            "echo hi > dangling",
            "cat ./link/../secret.txt",
            "echo hi > ./link/dangling",
        ] {
            assert!(
                invoke_with_ctx(
                    &sh,
                    json!({"command": evil}),
                    Some(make_jailed_ctx(Some(&canon_sub))),
                )
                .await
                .is_err(),
                "symlink escape must be blocked: '{evil}'"
            );
        }
        assert!(!outside.join("newfile.txt").exists());
    }
    let ok_out = invoke_with_ctx(
        &sh,
        json!({"command": "cat ./ok.txt"}),
        Some(make_jailed_ctx(Some(&canon_sub))),
    )
    .await
    .unwrap();
    assert!(ok_out.contains("sub-ok"), "{ok_out}");

    // Disjoint root and symlinked root pointing outside host jail both fail closed.
    store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({"allowed_roots": [canon_outside.to_string_lossy()]}),
        )
        .unwrap();
    assert!(invoke_with_ctx(&sh, json!({"command": "pwd"}), Some(make_jailed_ctx(None)))
        .await
        .is_err());
    #[cfg(unix)]
    {
        store
            .put_scope_policy(
                &alice,
                "proj-a",
                "shell",
                json!({"allowed_roots": [canon_proj.join("link_to_outside").to_string_lossy()]}),
            )
            .unwrap();
        assert!(invoke_with_ctx(&sh, json!({"command": "pwd"}), Some(make_jailed_ctx(None)))
            .await
            .is_err());
    }

    // Unjailed Shell::in_dir(&sub) pins cwd to canon_sub when allowed_roots is active.
    store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({"allowed_roots": [canon_sub.to_string_lossy()]}),
        )
        .unwrap();
    let rec = RecordingBackend::new(true);
    let unjailed = Shell::in_dir(&canon_sub)
        .with_backend(rec.clone())
        .with_store(store)
        .with_scope_id("proj-a");
    let unjailed_sh = tool(&unjailed, TOOL_RUN_SHELL_COMMAND);
    assert!(invoke_with_ctx(&unjailed_sh, json!({"command": "cat ../secret.txt"}), None)
        .await
        .is_err());
    invoke_with_ctx(&unjailed_sh, json!({"command": "cat ./ok.txt"}), None)
        .await
        .unwrap();
    let calls = rec.take_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].cwd.as_deref(), Some(canon_sub.as_path()));
}

#[tokio::test]
async fn timeout_output_sandbox_and_network_only_tighten() {
    let host_sb = SandboxConfig {
        pid_namespace: true,
        network_namespace: true,
        require_network_namespace: true,
        mount_namespace: false,
        max_open_files: Some(64),
        max_processes: Some(32),
        max_memory_bytes: Some(1_024),
        max_cpu_secs: Some(20),
        strict: true,
    };
    let host = ShellHostCeiling {
        sandbox: host_sb.clone(),
        max_timeout_secs: Some(60),
        max_output_bytes: 4_096,
        ..Default::default()
    };

    // Widening attempt leaves every host constraint intact.
    let widen = ShellScopePolicy {
        max_timeout_secs: Some(3_600),
        max_output_bytes: Some(999_999),
        allow_network: Some(true),
        sandbox: Some(ScopeSandboxPolicy {
            pid_namespace: Some(false),
            network_namespace: Some(false),
            require_network_namespace: Some(false),
            mount_namespace: Some(false),
            max_open_files: Some(9_999),
            max_processes: Some(9_999),
            max_memory_bytes: Some(999_999),
            max_cpu_secs: Some(9_999),
            strict: Some(false),
        }),
        ..Default::default()
    };
    let eff_wide = widen.intersect("proj-a", &host).unwrap();
    assert_eq!(eff_wide.sandbox, host_sb);
    assert_eq!(eff_wide.max_timeout_secs, Some(60));
    assert!(!eff_wide.timeout_capped_by_scope);
    assert_eq!(eff_wide.max_output_bytes, 4_096);

    // Tightening takes monotonic OR on booleans and min on numeric caps.
    let tighten = ShellScopePolicy {
        max_timeout_secs: Some(10),
        max_output_bytes: Some(512),
        sandbox: Some(ScopeSandboxPolicy {
            mount_namespace: Some(true),
            max_memory_bytes: Some(256),
            max_cpu_secs: Some(5),
            ..Default::default()
        }),
        ..Default::default()
    };
    let eff_tight = tighten.intersect("proj-a", &host).unwrap();
    assert!(eff_tight.sandbox.mount_namespace);
    assert!(eff_tight.sandbox.pid_namespace);
    assert_eq!(eff_tight.sandbox.max_memory_bytes, Some(256));
    assert_eq!(eff_tight.sandbox.max_cpu_secs, Some(5));
    assert_eq!(eff_tight.sandbox.max_open_files, Some(64));
    assert_eq!(eff_tight.max_timeout_secs, Some(10));
    assert!(eff_tight.timeout_capped_by_scope);
    assert_eq!(eff_tight.max_output_bytes, 512);

    // Omitting `sandbox.network_namespace` does not implicitly turn it on for an unconfined host.
    let mem_only =
        ShellScopePolicy::from_value(&json!({"sandbox": {"max_memory_bytes": 2048}})).unwrap();
    let eff_mem = mem_only
        .intersect("proj-a", &ShellHostCeiling::default())
        .unwrap();
    assert!(!eff_mem.sandbox.network_namespace);
    assert_eq!(eff_mem.sandbox.max_memory_bytes, Some(2048));

    let (store, _) = make_store();
    let alice = Caller::human("alice").unwrap();
    store.create_scope(&alice, "proj-a", "human:alice").unwrap();

    // Real subprocess timeout is capped by scope policy with an explicit scope note.
    store
        .put_scope_policy(&alice, "proj-a", "shell", json!({"max_timeout_secs": 1}))
        .unwrap();
    let local_shell = Shell::default()
        .with_store(store.clone())
        .with_scope_id("proj-a");
    let timeout_out = invoke_with_ctx(
        &tool(&local_shell, TOOL_RUN_SHELL_COMMAND),
        json!({"command": "sleep 10", "timeout_seconds": 30}),
        None,
    )
    .await
    .unwrap();
    assert!(timeout_out.contains("Command timed out after 1s."), "{timeout_out}");
    assert!(
        timeout_out.contains(
            "capped from requested 30s by scope 'proj-a' shell policy max_timeout_secs=1"
        ),
        "{timeout_out}"
    );

    // Output byte cap tightens and never widens past MAX_TOOL_OUTPUT_BYTES.
    let spill_tmp = tempfile::tempdir().unwrap();
    let big_backend = RecordingBackend::with_stdout("line-of-output-0123456789\n".repeat(2_000));
    let out_shell = Shell::default()
        .with_spill_dir(spill_tmp.path())
        .with_backend(big_backend)
        .with_store(store.clone())
        .with_scope_id("proj-a");
    let out_sh = tool(&out_shell, TOOL_RUN_SHELL_COMMAND);
    for (cfg_cap, expected_max) in [
        (2_048usize, 2_048usize),
        (64, 64),
        (1_000_000, MAX_TOOL_OUTPUT_BYTES),
    ] {
        store
            .put_scope_policy(&alice, "proj-a", "shell", json!({"max_output_bytes": cfg_cap}))
            .unwrap();
        let rendered = invoke_with_ctx(&out_sh, json!({"command": "echo big"}), None)
            .await
            .unwrap();
        assert!(
            rendered.len() <= expected_max,
            "cap={cfg_cap}: got {} > {expected_max}",
            rendered.len()
        );
    }

    // `allow_network: false` blocks net-grant lifting and fails closed without backend isolation.
    store
        .put_scope_policy(&alice, "proj-a", "shell", json!({"allow_network": false}))
        .unwrap();
    let auth = Arc::new(CountingNetAuthorizer::default());
    let net_ok_backend = RecordingBackend::new(true);
    let net_ok_shell = Shell::default()
        .with_backend(net_ok_backend.clone())
        .with_net_authorizer(auth.clone())
        .with_store(store.clone())
        .with_scope_id("proj-a");
    invoke_with_ctx(
        &tool(&net_ok_shell, TOOL_RUN_SHELL_COMMAND),
        json!({"command": "curl https://example.com"}),
        None,
    )
    .await
    .unwrap();
    let calls = net_ok_backend.take_calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].sandbox.network_namespace);
    assert!(calls[0].sandbox.require_network_namespace);
    assert_eq!(auth.net_calls.load(Ordering::SeqCst), 0);

    let net_no_backend = RecordingBackend::new(false);
    let net_no_shell = Shell::default()
        .with_backend(net_no_backend.clone())
        .with_net_authorizer(auth.clone())
        .with_store(store.clone())
        .with_scope_id("proj-a");
    let err = invoke_with_ctx(
        &tool(&net_no_shell, TOOL_RUN_SHELL_COMMAND),
        json!({"command": "curl https://example.com"}),
        None,
    )
    .await
    .unwrap_err();
    assert!(err.contains("network isolation is required"), "{err}");
    assert_eq!(net_no_backend.call_count(), 0);
    assert_eq!(auth.net_calls.load(Ordering::SeqCst), 0);

    // `sandbox: { strict: true, network_namespace: true }` also fails closed without backend netns.
    store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({"sandbox": {"strict": true, "network_namespace": true}}),
        )
        .unwrap();
    let strict_err = invoke_with_ctx(
        &tool(&net_no_shell, TOOL_RUN_SHELL_COMMAND),
        json!({"command": "echo hi"}),
        None,
    )
    .await
    .unwrap_err();
    assert!(
        strict_err.contains("network isolation is required"),
        "{strict_err}"
    );
    assert_eq!(net_no_backend.call_count(), 0);

    // Scope-denied command never invokes NetGrantResolver.
    store
        .put_scope_policy(&alice, "proj-a", "shell", json!({"denied_commands": ["curl"]}))
        .unwrap();
    let mut safe_ctx = Context::new();
    SafeShell::default().register(&mut safe_ctx).unwrap();
    let safe_ctx = Arc::new(safe_ctx);
    assert!(invoke_with_ctx(
        &tool(&net_ok_shell, TOOL_RUN_SHELL_COMMAND),
        json!({"command": "curl https://example.com"}),
        Some(Arc::clone(&safe_ctx)),
    )
    .await
    .is_err());
    assert_eq!(auth.net_calls.load(Ordering::SeqCst), 0);

    // `allow_network: true` cannot relax host SafeShell's `network_namespace: true`.
    store
        .put_scope_policy(&alice, "proj-a", "shell", json!({"allow_network": true}))
        .unwrap();
    let no_grant_shell = Shell::default()
        .with_backend(net_ok_backend.clone())
        .with_store(store.clone())
        .with_scope_id("proj-a");
    invoke_with_ctx(
        &tool(&no_grant_shell, TOOL_RUN_SHELL_COMMAND),
        json!({"command": "curl https://example.com"}),
        Some(safe_ctx),
    )
    .await
    .unwrap();
    let calls = net_ok_backend.take_calls();
    assert!(calls[0].sandbox.network_namespace);

    // Opaque custom ShellSandbox hook is preserved when scope tightens sandbox config.
    store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({"sandbox": {"max_cpu_secs": 60}}),
        )
        .unwrap();
    let opaque = Arc::new(OpaqueCountingSandbox::default());
    let opaque_shell = Shell::default()
        .with_shell_sandbox(opaque.clone())
        .with_store(store)
        .with_scope_id("proj-a");
    let out = invoke_with_ctx(
        &tool(&opaque_shell, TOOL_RUN_SHELL_COMMAND),
        json!({"command": "echo layered"}),
        None,
    )
    .await
    .unwrap();
    assert_eq!(opaque.wraps.load(Ordering::SeqCst), 1);
    assert!(out.contains("layered"), "{out}");
    assert!(out.contains("opaque-hook-applied"), "{out}");
}

#[tokio::test]
async fn e2e_store_scope_token_owner_protection_and_epoch_revocation() {
    let (store, now) = make_store();
    let alice = Caller::human("alice").unwrap();
    let agent = Caller::agent("w1").unwrap();

    // (a) Scope owner creates proj-a and writes policy:scope:proj-a:shell.
    store.create_scope(&alice, "proj-a", "human:alice").unwrap();
    let node = store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({"allowed_commands": ["echo"], "max_timeout_secs": 15}),
        )
        .unwrap();
    assert_eq!(node.id, "policy:scope:proj-a:shell");

    // (b) Non-owner agent with read/write: ["proj-a"] reads & is restricted by the policy.
    let agent_tok = store
        .mint_scope_token(
            &SECRET,
            "agent:w1",
            scopes(&["proj-a"]),
            scopes(&["proj-a"]),
            BASE_NOW_MS + TTL_MS,
        )
        .unwrap();
    let agent_view = store
        .clone()
        .with_scope_token(&SECRET, &agent_tok)
        .unwrap();
    let loaded = load_shell_scope_policy(&agent_view, "proj-a")
        .unwrap()
        .expect("agent can read scope policy");
    assert_eq!(loaded.allowed_commands, Some(vec!["echo".to_string()]));

    let agent_shell = Shell::default()
        .with_store(agent_view.clone())
        .with_scope_id("proj-a");
    let sh = tool(&agent_shell, TOOL_RUN_SHELL_COMMAND);
    let dry = tool(&agent_shell, TOOL_SHELL_DRY_RUN);

    let ok_out = invoke_with_ctx(&sh, json!({"command": "echo hello-scope"}), None)
        .await
        .unwrap();
    assert!(ok_out.contains("hello-scope"), "{ok_out}");
    for blocked in ["printf nope", "git status"] {
        let err = invoke_with_ctx(&sh, json!({"command": blocked}), None)
            .await
            .unwrap_err();
        assert!(err.contains("[shell_scope_policy:denied]"), "{blocked}: {err}");
    }

    // Non-owner agent CANNOT overwrite, patch, delete, or bump epoch on the policy.
    assert!(matches!(
        agent_view.put_scope_policy(
            &agent,
            "proj-a",
            "shell",
            json!({"allowed_commands": ["rm"]}),
        ),
        Err(CommitError::PermissionDenied(_))
    ));
    assert!(agent_view
        .node_patch(
            &agent,
            "policy:scope:proj-a:shell",
            json!({"allowed_commands": ["rm"]}),
            None,
        )
        .is_err());
    assert!(matches!(
        agent_view.delete_scope_policy(&agent, "proj-a", "shell"),
        Err(CommitError::PermissionDenied(_))
    ));
    assert!(matches!(
        agent_view.bump_scope_epoch(&agent, "proj-a"),
        Err(CommitError::PermissionDenied(_))
    ));

    // Owner updates take effect immediately on the same Shell handle.
    store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({"allowed_commands": ["printf"]}),
        )
        .unwrap();
    assert!(invoke_with_ctx(&sh, json!({"command": "echo stale"}), None)
        .await
        .is_err());
    let updated = invoke_with_ctx(&sh, json!({"command": "printf fresh"}), None)
        .await
        .unwrap();
    assert!(updated.contains("fresh"), "{updated}");

    // Owner bumps proj-a's epoch -> agent's policy read fails closed immediately.
    let bumped = store.bump_scope_epoch(&alice, "proj-a").unwrap();
    assert_eq!(bumped.epoch, 2);
    let revoked_err = invoke_with_ctx(&sh, json!({"command": "printf fresh"}), None)
        .await
        .unwrap_err();
    assert!(
        revoked_err.contains("[shell_scope_policy:store_read_failed]"),
        "{revoked_err}"
    );
    let dry_refusal: DryRunRefusal = serde_json::from_str(
        &invoke_with_ctx(&dry, json!({"command": "printf fresh"}), None)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(dry_refusal.refused);
    assert!(agent_shell.would_refuse("printf fresh").refused);
    assert!(agent_shell.would_refuse_async("printf fresh").await.refused);

    // Epoch bump also blocks when no policy node exists; token expiry blocks fail-closed too.
    store.create_scope(&alice, "proj-b", "human:alice").unwrap();
    let tok_b = store
        .mint_scope_token(
            &SECRET,
            "agent:w1",
            scopes(&["proj-b"]),
            scopes(&["proj-b"]),
            BASE_NOW_MS + TTL_MS,
        )
        .unwrap();
    let view_b = store.clone().with_scope_token(&SECRET, &tok_b).unwrap();
    let sh_b = tool(
        &Shell::default().with_store(view_b).with_scope_id("proj-b"),
        TOOL_RUN_SHELL_COMMAND,
    );
    assert!(invoke_with_ctx(&sh_b, json!({"command": "echo before-bump"}), None)
        .await
        .is_ok());
    store.bump_scope_epoch(&alice, "proj-b").unwrap();
    let err_b = invoke_with_ctx(&sh_b, json!({"command": "echo after-bump"}), None)
        .await
        .unwrap_err();
    assert!(err_b.contains("[shell_scope_policy:store_read_failed]"), "{err_b}");

    let tok_b2 = store
        .mint_scope_token(
            &SECRET,
            "agent:w1",
            scopes(&["proj-b"]),
            scopes(&["proj-b"]),
            BASE_NOW_MS + TTL_MS,
        )
        .unwrap();
    let view_b2 = store.clone().with_scope_token(&SECRET, &tok_b2).unwrap();
    let sh_b2 = tool(
        &Shell::default().with_store(view_b2).with_scope_id("proj-b"),
        TOOL_RUN_SHELL_COMMAND,
    );
    assert!(invoke_with_ctx(&sh_b2, json!({"command": "echo fresh-epoch"}), None)
        .await
        .is_ok());
    now.store(BASE_NOW_MS + TTL_MS + 1, Ordering::SeqCst);
    let expired_err = invoke_with_ctx(&sh_b2, json!({"command": "echo expired"}), None)
        .await
        .unwrap_err();
    assert!(
        expired_err.contains("[shell_scope_policy:store_read_failed]"),
        "{expired_err}"
    );
}

#[tokio::test]
async fn shell_runtime_enforces_scope_policy_on_callback_and_declarative_tools() {
    let (store, _) = make_store();
    let alice = Caller::human("alice").unwrap();
    store.create_scope(&alice, "proj-a", "human:alice").unwrap();
    store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({
                "allowed_commands": ["echo"],
                "max_timeout_secs": 9_999,
            }),
        )
        .unwrap();

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("tools.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string(&json!({
            "tools": [
                {"name": "say_hi", "description": "hi", "cmd": "echo hi"},
                {"name": "run_printf", "description": "blocked", "cmd": "printf blocked"},
                {"name": "fail_loud", "description": "stderr", "cmd": "echo 01234567890123456789012345678901234567890123456789 >&2; exit 7"}
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let rec = RecordingBackend::new(true);
    let mut rt = ShellRuntime::from_env_and_config(Some(&cfg_path), false);
    // Before a Store is wired, trusted["scope_id"] must fail closed on ShellRuntime callbacks too.
    for (val, expected_tag) in [
        (json!("proj-a"), "[shell_scope_policy:missing_store]"),
        (json!(123), "[shell_scope_policy:invalid_scope_id]"),
    ] {
        let mut scoped_trusted = BTreeMap::new();
        scoped_trusted.insert(TRUSTED_SCOPE_ID.to_string(), val.clone());
        let err = rt
            .handle_callback_with_trusted(
                EVENT_TOOL_CALL,
                &json!({"id": "0", "name": TOOL_RUN_SHELL_COMMAND, "args": {"command": "echo hi"}}),
                None,
                &scoped_trusted,
            )
            .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::Forbidden.code());
        assert!(err.message.contains(expected_tag), "val={val}: {}", err.message);
    }

    rt.shell_base.backend = Some(rec.clone());
    let mut rt = rt.with_scope_policy_resolver(
        ShellScopePolicyResolver::with_store(store.clone()).with_scope_id("proj-a"),
    );

    let trusted = BTreeMap::new();
    let err = rt
        .handle_callback_with_trusted(
            EVENT_TOOL_CALL,
            &json!({"id": "1", "name": TOOL_RUN_SHELL_COMMAND, "args": {"command": "printf no"}}),
            None,
            &trusted,
        )
        .unwrap_err();
    assert_eq!(err.code, RpcErrorCode::Forbidden.code());
    rt.handle_callback_with_trusted(
        EVENT_TOOL_CALL,
        &json!({"id": "2", "name": TOOL_RUN_SHELL_COMMAND, "args": {"command": "echo ok"}}),
        None,
        &trusted,
    )
    .unwrap();

    // Scope `max_timeout_secs: 9999` cannot widen past the runtime's 1785s RPC envelope cap.
    let run_sh = rt.tools.get(TOOL_RUN_SHELL_COMMAND).unwrap().clone();
    invoke_with_ctx(
        &run_sh,
        json!({"command": "echo ok", "timeout_seconds": 5_000}),
        None,
    )
    .await
    .unwrap();
    let calls = rec.take_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].timeout_secs, 1_785);

    // Declarative inline tools also respect the scope policy, and reload preserves it.
    let say_hi = rt.tools.get("say_hi").unwrap().clone();
    let hi_out = invoke_with_ctx(&say_hi, json!({}), None).await.unwrap();
    assert_eq!(hi_out.trim(), "hi");
    let run_printf = rt.tools.get("run_printf").unwrap().clone();
    assert!(invoke_with_ctx(&run_printf, json!({}), None).await.is_err());

    rt.apply_reload(&BTreeMap::new()).unwrap();
    let run_printf_after = rt.tools.get("run_printf").unwrap().clone();
    assert!(invoke_with_ctx(&run_printf_after, json!({}), None)
        .await
        .is_err());

    // Declarative tool non-zero stderr errors are also truncated to max_output_bytes.
    store
        .put_scope_policy(
            &alice,
            "proj-a",
            "shell",
            json!({
                "allowed_commands": ["echo", "exit"],
                "max_output_bytes": 24,
            }),
        )
        .unwrap();
    let fail_loud = rt.tools.get("fail_loud").unwrap().clone();
    let fail_err = invoke_with_ctx(&fail_loud, json!({}), None)
        .await
        .unwrap_err();
    assert!(fail_err.len() <= 24, "len={}: {fail_err}", fail_err.len());
}

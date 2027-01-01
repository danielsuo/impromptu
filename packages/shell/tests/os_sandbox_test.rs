//! Integration tests proving `packages/shell` wires `ReadOnly` and
//! `WriteScoped` [`SandboxProfile`] execution through
//! `impromptu_permissions::sandbox::wrap_shell_command` and fails closed on
//! [`SandboxError::Unavailable`] and unsupported backends.

#![forbid(unsafe_code)]

use async_trait::async_trait;
use impromptu_core::{Context, Event, Func, Input};
use impromptu_permissions::sandbox::{
    SandboxBackend, SandboxError, SandboxProfile,
};
use impromptu_shell::{
    build_os_sandboxed_command, BashExecOutput, BashExecRequest, BashOperations, ContainerBackend,
    LocalShellBackend, RemoteSshBackend, SandboxConfig, Shell, TOOL_RUN_SHELL_COMMAND,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

fn shell_tool(shell: &Shell) -> Func {
    shell
        .tools()
        .into_iter()
        .find(|f| f.name == TOOL_RUN_SHELL_COMMAND)
        .expect("run_shell_command tool")
}

async fn invoke_shell(
    shell: &Shell,
    command: &str,
    ctx: Option<Arc<Context>>,
) -> Result<String, String> {
    let func = shell_tool(shell);
    let mut inp = Input::new(
        func.name.clone(),
        Event::new("tool.call", json!({ "command": command, "timeout_seconds": 10 })),
        1,
    );
    if let Some(c) = ctx {
        inp = inp.with_ctx(c);
    }
    let out = func.invoke(inp, None).await?;
    Ok(out.as_text().map(str::to_string).unwrap_or_default())
}

#[derive(Default)]
struct RecordingBackend {
    calls: AtomicUsize,
}

#[async_trait]
impl BashOperations for RecordingBackend {
    async fn exec(&self, _req: BashExecRequest) -> Result<BashExecOutput, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(BashExecOutput::default())
    }
}

#[tokio::test]
async fn unavailable_backend_fails_closed_without_executing_command() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).expect("mkdir ws");
    let marker = ws.join("must_not_exist.txt");

    let unavail = SandboxBackend::Unavailable {
        reason: "synthetic test outage".into(),
    };
    let profiles = [
        SandboxProfile::ReadOnly {
            allowed_read_roots: vec![ws.clone()],
            allow_network: false,
        },
        SandboxProfile::WriteScoped {
            writable_roots: vec![ws.clone()],
            deny_read_paths: vec![],
            allow_network: false,
        },
    ];

    for profile in profiles {
        let direct = build_os_sandboxed_command(
            &profile,
            Some(&unavail),
            "bash",
            &["-c".into(), "true".into()],
            &ws,
        );
        assert!(matches!(direct, Err(SandboxError::Unavailable { .. })));

        let shell = Shell::in_dir(&ws)
            .with_sandbox_profile(profile)
            .with_backend(Arc::new(LocalShellBackend::with_sandbox_backend(
                unavail.clone(),
            )));
        let err = invoke_shell(
            &shell,
            &format!("touch '{}'", marker.display()),
            None,
        )
        .await
        .expect_err("restricted profile must fail closed when backend is unavailable");
        assert!(
            err.contains("sandbox unavailable") && err.contains("synthetic test outage"),
            "unexpected error: {err}"
        );
        assert!(!marker.exists(), "command must never execute unsandboxed");
    }

    // Explicit `Unsandboxed` still executes even when no OS sandbox backend exists.
    let ok_marker = ws.join("unsandboxed_ok.txt");
    let unsandboxed = Shell::in_dir(&ws)
        .with_sandbox_profile(SandboxProfile::Unsandboxed)
        .with_backend(Arc::new(LocalShellBackend::with_sandbox_backend(unavail)));
    invoke_shell(&unsandboxed, &format!("touch '{}'", ok_marker.display()), None)
        .await
        .expect("unsandboxed passthrough");
    assert!(ok_marker.exists());
}

#[tokio::test]
async fn remote_and_custom_backends_fail_closed_on_restricted_profiles() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let profile = SandboxProfile::ReadOnly {
        allowed_read_roots: vec![tmp.path().to_path_buf()],
        allow_network: false,
    };

    let recorder = Arc::new(RecordingBackend::default());
    let shell = Shell::in_dir(tmp.path())
        .with_sandbox_profile(profile.clone())
        .with_backend(recorder.clone());
    let err = invoke_shell(&shell, "echo hi", None)
        .await
        .expect_err("custom backend without OS sandbox support must fail closed");
    assert!(err.contains("sandbox unavailable"), "{err}");
    assert_eq!(recorder.calls.load(Ordering::SeqCst), 0);

    let req = BashExecRequest {
        command: "echo hi".into(),
        timeout_secs: 5,
        cwd: Some(tmp.path().to_path_buf()),
        sandbox_profile: Some(profile),
        ..Default::default()
    };
    let ctr_err = ContainerBackend::exec("ctr_1", "/work")
        .with_runtime_bin("/nonexistent/podman")
        .exec(req.clone())
        .await
        .expect_err("container backend must fail closed");
    assert!(ctr_err.contains("container_backend"), "{ctr_err}");

    let ssh_err = RemoteSshBackend::new("user@example.invalid", "/work")
        .with_ssh_bin("/nonexistent/ssh")
        .exec(req)
        .await
        .expect_err("ssh backend must fail closed");
    assert!(ssh_err.contains("remote_ssh_backend"), "{ssh_err}");
}

#[tokio::test]
async fn env_round_trip_and_malformed_env_fails_closed() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let profile = SandboxProfile::WriteScoped {
        writable_roots: vec![tmp.path().to_path_buf()],
        deny_read_paths: vec![PathBuf::from("/tmp/secret")],
        allow_network: false,
    };
    let env_map: BTreeMap<String, String> = Shell::in_dir(tmp.path())
        .with_sandbox_profile(profile.clone())
        .to_env()
        .into_iter()
        .collect();
    let restored = Shell::from_env_map(&env_map);
    assert_eq!(restored.sandbox_profile, Some(profile));

    let mut bad_env = BTreeMap::new();
    bad_env.insert("IMP_SHELL_OS_SANDBOX_JSON".into(), "{not-json".into());
    let bad_shell = Shell::from_env_map(&bad_env);
    let marker = tmp.path().join("bad_env_marker.txt");
    let err = invoke_shell(&bad_shell, &format!("touch '{}'", marker.display()), None)
        .await
        .expect_err("malformed IMP_SHELL_OS_SANDBOX_JSON must fail closed");
    assert!(err.contains("IMP_SHELL_OS_SANDBOX_JSON"), "{err}");
    assert!(!marker.exists());

    // Round-tripping a malformed-env Shell preserves the fail-closed refusal.
    let re_env: BTreeMap<String, String> = bad_shell.to_env().into_iter().collect();
    let re_bad = Shell::from_env_map(&re_env);
    let re_err = invoke_shell(&re_bad, &format!("touch '{}'", marker.display()), None)
        .await
        .expect_err("round-tripped malformed IMP_SHELL_OS_SANDBOX_JSON must fail closed");
    assert!(re_err.contains("IMP_SHELL_OS_SANDBOX_JSON"), "{re_err}");
    assert!(!marker.exists());
}

#[tokio::test]
async fn ctx_profile_cannot_widen_host_and_rejects_overlapping_deny_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ws = tmp.path().join("ws");
    let secret = ws.join("secret");
    fs::create_dir_all(&secret).expect("mkdir secret");

    // Host restricted + ctx Unsandboxed still enforces restricted profile (fails closed on Unavailable).
    let unavail = SandboxBackend::Unavailable {
        reason: "still restricted".into(),
    };
    let shell = Shell::in_dir(&ws)
        .with_sandbox_profile(SandboxProfile::ReadOnly {
            allowed_read_roots: vec![ws.clone()],
            allow_network: false,
        })
        .with_backend(Arc::new(LocalShellBackend::with_sandbox_backend(unavail)));
    let mut ctx = Context::new();
    ctx.extensions.insert(SandboxProfile::Unsandboxed);
    let err = invoke_shell(&shell, "echo hi", Some(Arc::new(ctx)))
        .await
        .expect_err("ctx Unsandboxed must not widen host ReadOnly");
    assert!(err.contains("still restricted"), "{err}");

    // Tightening WriteScoped (with nested deny) + ReadOnly rejects the overlapping root.
    let ws_shell = Shell::in_dir(&ws).with_sandbox_profile(SandboxProfile::WriteScoped {
        writable_roots: vec![ws.clone()],
        deny_read_paths: vec![secret],
        allow_network: false,
    });
    let mut ro_ctx = Context::new();
    ro_ctx.extensions.insert(SandboxProfile::ReadOnly {
        allowed_read_roots: vec![ws.clone()],
        allow_network: false,
    });
    let conflict = invoke_shell(&ws_shell, "echo hi", Some(Arc::new(ro_ctx)))
        .await
        .expect_err("overlapping deny_read_paths must fail closed");
    assert!(conflict.contains("conflicts with denied path"), "{conflict}");

    // Tightening WriteScoped (with custom deny outside sensitive_home_denylist) + ReadOnly
    // fails closed rather than silently dropping a system-root deny path.
    let sys_deny_shell = Shell::in_dir(&ws).with_sandbox_profile(SandboxProfile::WriteScoped {
        writable_roots: vec![ws.clone()],
        deny_read_paths: vec![PathBuf::from("/etc/hosts")],
        allow_network: false,
    });
    let mut sys_ro_ctx = Context::new();
    sys_ro_ctx.extensions.insert(SandboxProfile::ReadOnly {
        allowed_read_roots: vec![ws.clone()],
        allow_network: false,
    });
    let sys_err = invoke_shell(&sys_deny_shell, "echo hi", Some(Arc::new(sys_ro_ctx)))
        .await
        .expect_err("custom deny_read_path must not be dropped when narrowing to ReadOnly");
    assert!(sys_err.contains("custom deny_read_path"), "{sys_err}");

    // require_network_namespace=true or strict=true with non-Full backend fails closed.
    let backend = LocalShellBackend::with_sandbox_backend(SandboxBackend::Landlock { abi: 6 });
    for sandbox in [
        SandboxConfig {
            network_namespace: true,
            require_network_namespace: true,
            ..SandboxConfig::unconfined()
        },
        SandboxConfig {
            network_namespace: true,
            strict: true,
            ..SandboxConfig::unconfined()
        },
    ] {
        let net_err = backend
            .exec(BashExecRequest {
                command: "true".into(),
                timeout_secs: 5,
                cwd: Some(ws.clone()),
                sandbox,
                sandbox_profile: Some(SandboxProfile::ReadOnly {
                    allowed_read_roots: vec![ws.clone()],
                    allow_network: true,
                }),
                ..Default::default()
            })
            .await
            .expect_err("TcpOnly Landlock cannot satisfy require_network_namespace/strict");
        assert!(
            net_err.contains("require_network_namespace/strict"),
            "{net_err}"
        );
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn linux_kernel_confines_read_only_and_write_scoped_shell_commands() {
    use impromptu_core::tool::DoorClass;
    use impromptu_permissions::policy::{
        ActionMatcher, PermissionRule, RuleEffect, RuleLifetime, ScopeMatcher,
    };
    use impromptu_permissions::sandbox::{probe_availability, SandboxAvailability};
    use impromptu_permissions::{sandbox_profile_for_rule, EvalContext};
    use impromptu_shell::{SafeShell, ShellSandbox};

    let avail = probe_availability();
    if let SandboxAvailability::Unavailable { reason } = &avail {
        eprintln!("[os_sandbox_test] skipping live kernel check; unavailable: {reason}");
        return;
    }
    eprintln!("[os_sandbox_test] live kernel availability={avail:?}");

    let tmp = tempfile::tempdir().expect("tempdir");
    let ws = fs::canonicalize(tmp.path()).expect("canon tmp").join("ws");
    let outside = fs::canonicalize(tmp.path())
        .expect("canon tmp")
        .join("outside");
    fs::create_dir_all(&ws).expect("mkdir ws");
    fs::create_dir_all(&outside).expect("mkdir outside");
    let readable = ws.join("hello.txt");
    let outside_secret = outside.join("secret.txt");
    fs::write(&readable, "hello-from-ws\n").expect("write hello");
    fs::write(&outside_secret, "top-secret\n").expect("write secret");
    let escape_link = ws.join("escape_link.txt");
    std::os::unix::fs::symlink(&outside_secret, &escape_link).expect("symlink");

    // 1. ReadOnly via `Shell` `run_shell_command` (plus `SafeShell` network_namespace=true):
    //    can read inside `ws` and redirect to `/dev/null`, cannot write inside `ws` or read outside.
    let ro_profile = SandboxProfile::ReadOnly {
        allowed_read_roots: vec![ws.clone()],
        allow_network: false,
    };
    let ro_shell = Shell::in_dir(&ws)
        .with_sandbox_profile(ro_profile.clone())
        .with_shell_sandbox(Arc::new(SandboxConfig::default()) as Arc<dyn ShellSandbox>);
    let read_out = invoke_shell(&ro_shell, "cat hello.txt 2>/dev/null", None)
        .await
        .expect("read allowed file under ReadOnly + SafeShell netns");
    assert!(read_out.contains("hello-from-ws"), "got: {read_out}");

    let ro_blocked = ws.join("ro_blocked.txt");
    let backend = LocalShellBackend::default();
    let ro_write = backend
        .exec(BashExecRequest {
            command: format!("printf nope > '{}'", ro_blocked.display()),
            timeout_secs: 10,
            cwd: Some(ws.clone()),
            sandbox: SandboxConfig::default(),
            sandbox_profile: Some(ro_profile.clone()),
            ..Default::default()
        })
        .await
        .expect("sandboxed process exits non-zero");
    assert_ne!(ro_write.exit_code, 0, "ReadOnly write must fail: {ro_write:?}");
    assert!(!ro_blocked.exists(), "ReadOnly must block writes inside allowed root");

    let ro_outside = backend
        .exec(BashExecRequest {
            command: format!("cat '{}'", outside_secret.display()),
            timeout_secs: 10,
            cwd: Some(ws.clone()),
            sandbox: SandboxConfig::unconfined(),
            sandbox_profile: Some(ro_profile),
            ..Default::default()
        })
        .await
        .expect("sandboxed process exits non-zero");
    assert_ne!(ro_outside.exit_code, 0, "ReadOnly outside read must fail");
    assert!(!ro_outside.stdout.contains("top-secret"));

    // 2. WriteScoped derived from a `PermissionRule` (`Where=[PathPrefix(ws)]`):
    //    allows writes inside `ws`, blocks `../` traversal, symlink escape, and outside reads.
    let rule = PermissionRule {
        id: "rule-ws-write".into(),
        effect: RuleEffect::Allow,
        what: vec![ActionMatcher::Class(DoorClass::TwoWay)],
        where_scopes: vec![ScopeMatcher::PathPrefix(ws.to_string_lossy().into_owned())],
        when: RuleLifetime::Always,
        created_at_ms: 1_700_000_000_000,
        created_by: "human:owner".into(),
    };
    let rw_profile = sandbox_profile_for_rule(
        &rule,
        &EvalContext {
            cwd: Some(ws.clone()),
            workspace_root: Some(ws.clone()),
            effective_class: Some(DoorClass::TwoWay),
            allow_network: false,
            extra_deny_read_paths: vec![outside.clone()],
        },
    );
    assert!(matches!(rw_profile, SandboxProfile::WriteScoped { .. }));

    let rw_shell = Shell::in_dir(&ws).with_sandbox_profile(rw_profile.clone());
    let mut ctx = Context::new();
    ctx.extensions.insert(SafeShell::from_shell(&rw_shell));
    let _ = invoke_shell(&rw_shell, "printf ok > inside.txt", Some(Arc::new(ctx)))
        .await
        .expect("write inside WriteScoped root");
    assert_eq!(
        fs::read_to_string(ws.join("inside.txt")).expect("inside.txt created"),
        "ok"
    );

    let escaped = outside.join("escaped.txt");
    let trav = backend
        .exec(BashExecRequest {
            command: "printf pwn > ../outside/escaped.txt".into(),
            timeout_secs: 10,
            cwd: Some(ws.clone()),
            sandbox: SandboxConfig::unconfined(),
            sandbox_profile: Some(rw_profile.clone()),
            ..Default::default()
        })
        .await
        .expect("sandboxed traversal exits non-zero");
    assert_ne!(trav.exit_code, 0, "traversal write must fail: {trav:?}");
    assert!(!escaped.exists(), "WriteScoped must block ../ traversal writes");

    let sym = backend
        .exec(BashExecRequest {
            command: "cat escape_link.txt".into(),
            timeout_secs: 10,
            cwd: Some(ws.clone()),
            sandbox: SandboxConfig::unconfined(),
            sandbox_profile: Some(rw_profile),
            ..Default::default()
        })
        .await
        .expect("sandboxed symlink read exits non-zero");
    assert_ne!(sym.exit_code, 0, "symlink escape read must fail: {sym:?}");
    assert!(!sym.stdout.contains("top-secret"));

    // 3. Per-context ReadOnly tightens a host WriteScoped shell.
    let mut tighten_ctx = Context::new();
    tighten_ctx.extensions.insert(SandboxProfile::ReadOnly {
        allowed_read_roots: vec![ws.clone()],
        allow_network: false,
    });
    let _ = invoke_shell(
        &rw_shell,
        "printf nope > tightened_blocked.txt",
        Some(Arc::new(tighten_ctx)),
    )
    .await
    .expect("tightened command returns formatted output");
    assert!(
        !ws.join("tightened_blocked.txt").exists(),
        "ctx ReadOnly must tighten host WriteScoped and block writes"
    );
}

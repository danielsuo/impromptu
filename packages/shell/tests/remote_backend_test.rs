//! Hermetic behavioral tests for `ContainerBackend` and `RemoteSshBackend` (`BashOperations`).

use impromptu_core::{Func, Input, Output};
use impromptu_shell::{
    posix_shell_quote, BashExecRequest, BashOperations, ContainerBackend, ContainerBashExt,
    ContainerTarget, RemoteSshBackend, SandboxConfig, Shell,
};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

async fn call_tool(tools: &[Func], name: &str, payload: Value) -> Result<Output, String> {
    let f = tools.iter().find(|t| t.name == name).unwrap();
    f.invoke(Input::new(f.name.clone(), impromptu_core::Event::new("tool", payload), 0), None).await
}

fn write_exec_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, body).unwrap();
    let mut perms = fs::metadata(&p).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&p, perms).unwrap();
    p
}

#[test]
fn container_and_ssh_argv_hygiene_blocks_option_injection_secrets_and_traversal() {
    // Container Exec argv with `-e KEY` (never KEY=VALUE in argv).
    let exec_b = ContainerBackend::exec("ctr_42", "/remote/workspace")
        .with_runtime_bin("podman")
        .with_user("1000:1000")
        .with_env_passthrough(vec!["CARGO_TERM_COLOR".into()]);
    let req = BashExecRequest {
        command: "echo 'hi $USER'".into(),
        timeout_secs: 15,
        cwd: Some(PathBuf::from("/local/different/root")),
        env_passthrough: vec!["RUST_LOG".into()],
        sandbox: SandboxConfig::default(),
        sandbox_profile: None,
        cancel: None,
    };
    let (bin, argv, keys) = exec_b.build_command(&req).unwrap();
    assert_eq!(bin, "podman");
    assert_eq!(keys, vec!["CARGO_TERM_COLOR", "RUST_LOG"]);
    assert_eq!(
        argv,
        vec![
            "exec",
            "-i",
            "-w",
            "/remote/workspace",
            "--user",
            "1000:1000",
            "-e",
            "CARGO_TERM_COLOR",
            "-e",
            "RUST_LOG",
            "ctr_42",
            "sh",
            "-c",
            "echo 'hi $USER'",
        ]
    );
    // Secrets / KEY=VALUE in env_passthrough MUST be rejected.
    let bad_env = ContainerBackend::exec("ctr_42", "/work")
        .with_env_passthrough(vec!["API_KEY=supersecret".into()]);
    assert!(bad_env.validate().is_err());

    // Leading `-` container ID or image or `..` workdir MUST be rejected.
    assert!(ContainerBackend::exec("-privileged", "/work").validate().is_err());
    assert!(ContainerBackend::run("--privileged", "/work").validate().is_err());
    assert!(ContainerBackend::exec("ctr_42", "/work/../etc").validate().is_err());

    // Container Run argv includes hardening flags and mount mode.
    let run_b = ContainerBackend {
        runtime_bin: "docker".into(),
        target: ContainerTarget::Run {
            container_image: "alpine:3.20".into(),
            mount_host_dir: Some(PathBuf::from("/tmp/host_ws")),
            network_none: true,
            cap_drop_all: true,
            memory_limit: Some("512m".into()),
            cpus: Some("2".into()),
        },
        workdir: "/workspace".into(),
        user: None,
        read_only: true,
        env_passthrough: vec![],
    };
    let (_, run_argv, _) = run_b
        .build_command(&BashExecRequest {
            command: "ls".into(),
            timeout_secs: 10,
            cwd: Some(PathBuf::from("/tmp/host_ws/sub")),
            env_passthrough: vec![],
            sandbox: SandboxConfig::default(),
            sandbox_profile: None,
            cancel: None,
        })
        .unwrap();
    assert!(run_argv.contains(&"--read-only".to_string()));
    assert!(run_argv.contains(&"--network=none".to_string()));
    assert!(run_argv.contains(&"--cap-drop=ALL".to_string()));
    assert!(run_argv.contains(&"--memory=512m".to_string()));
    assert!(run_argv.contains(&"--cpus=2".to_string()));
    assert!(run_argv.contains(&"/tmp/host_ws:/workspace:ro".to_string()));
    assert!(run_argv.windows(2).any(|w| w == ["-w", "/workspace/sub"]));

    // SSH argv enforces `-T`, `BatchMode=yes`, `--`, and rejects dangerous flags.
    let ssh_b = RemoteSshBackend::new("dev@buildbox.internal", "/remote/app")
        .with_port(2222)
        .with_control_path("/tmp/ssh-ctl");
    let (sbin, sargv) = ssh_b.build_command(&req).unwrap();
    assert_eq!(sbin, "ssh");
    assert_eq!(sargv[0], "-T");
    assert!(sargv.windows(2).any(|w| w == ["-o", "BatchMode=yes"]));
    assert!(sargv.windows(2).any(|w| w == ["-p", "2222"]));
    let dd = sargv.iter().position(|a| a == "--").expect("missing --");
    assert_eq!(sargv[dd + 1], "dev@buildbox.internal");
    assert_eq!(sargv[dd + 2], "cd '/remote/app' && echo 'hi $USER'");

    // Leading `-` destination and dangerous SSH execution/include/forwarding options MUST be rejected.
    assert!(RemoteSshBackend::new("-oProxyCommand=id", "/remote/app").validate().is_err());
    for forbidden in [
        ("ProxyCommand", "touch /tmp/pwn"),
        ("KnownHostsCommand", "/bin/sh -c id"),
        ("Include", "/tmp/evil_ssh_config"),
        ("Match", "all"),
        ("ProxyJump", "bastion"),
        ("ForwardAgent", "yes"),
        ("LocalForward", "8080 127.0.0.1:80"),
        ("PKCS11Provider", "/tmp/evil.so"),
        ("BatchMode", "no"),
    ] {
        assert!(
            RemoteSshBackend::new("user@host", "/remote/app")
                .with_extra_option(forbidden.0, forbidden.1)
                .validate()
                .is_err(),
            "expected SSH option '{}' to be rejected",
            forbidden.0
        );
    }
    assert!(posix_shell_quote("ok'$(id)`uname`").unwrap().starts_with('\''));
    assert!(posix_shell_quote("bad\0nul").is_err());
}

#[tokio::test]
async fn shell_tools_with_container_and_ssh_backends_preserve_spillover_and_nonexistent_remote_root() {
    let dir = tempfile::tempdir().unwrap();
    let local_ws = dir.path().join("local_ws");
    let spill_dir = dir.path().join("spill");
    fs::create_dir_all(&local_ws).unwrap();
    fs::create_dir_all(&spill_dir).unwrap();
    let argv_log = dir.path().join("argv.log");

    // Fake OCI shim (pure POSIX /bin/sh, zero python3 dep) recording argv and emitting >60KB.
    let fake_docker = write_exec_script(
        dir.path(),
        "fake-docker",
        &format!(
            r#"#!/bin/sh
printf '%s\n' "$@" > '{}'
i=0
while [ "$i" -lt 2500 ]; do
  printf 'line-%04d: payload-0123456789abcdef0123456789\n' "$i"
  i=$((i + 1))
done
"#,
            argv_log.display()
        ),
    );

    // Deliberately use a remote workdir that does NOT exist on the local host!
    let container = ContainerBackend::exec("worker_ctr", "/nonexistent/remote/container_ws")
        .with_runtime_bin(fake_docker.to_str().unwrap());
    let tools = Shell::in_dir(&local_ws)
        .with_spill_dir(&spill_dir)
        .with_backend(Arc::new(container));
    let ts = tools.tools();

    // Side-effect-free would_refuse passes on valid command & refuses bad config.
    let refusal = tools.would_refuse_async("echo ok").await;
    assert!(!refusal.refused, "expected clean dry-run: {refusal:?}");

    let out = call_tool(&ts, "run_shell_command", json!({"command": "echo hello-from-container"}))
        .await
        .unwrap();
    let txt = out.as_text().unwrap_or_default().to_string();
    assert!(txt.contains("line-0000"), "missing head output: {txt}");
    assert!(txt.contains("line-2499"), "missing tail output");
    assert!(
        txt.contains("Full output saved to:") || txt.contains("omitted"),
        "expected Shell truncation/spillover notice, got tail: {}",
        &txt[txt.len().saturating_sub(200)..]
    );
    let recorded_argv: Vec<String> = fs::read_to_string(&argv_log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert!(recorded_argv.windows(2).any(|w| w == ["-w", "/nonexistent/remote/container_ws"]));
    assert_eq!(recorded_argv.last().map(String::as_str), Some("echo hello-from-container"));

    // Fake SSH shim (pure POSIX /bin/sh) verifying `-T -o BatchMode=yes -- dest remote_cmd`.
    let ssh_log = dir.path().join("ssh_argv.log");
    let fake_ssh = write_exec_script(
        dir.path(),
        "fake-ssh",
        &format!(
            r#"#!/bin/sh
printf '%s\n' "$@" > '{}'
echo "ssh-ok"
"#,
            ssh_log.display()
        ),
    );
    let ssh_backend = RemoteSshBackend::new("ops@remote.example", "/nonexistent/remote/ssh_ws")
        .with_ssh_bin(fake_ssh.to_str().unwrap());
    let ssh_ts = Shell::in_dir(&local_ws).with_backend(Arc::new(ssh_backend)).tools();
    let ssh_out = call_tool(&ssh_ts, "run_shell_command", json!({"command": "printf 'remote-ok'"}))
        .await
        .unwrap();
    assert!(ssh_out.as_text().unwrap_or_default().contains("ssh-ok"));
    let recorded_ssh: Vec<String> = fs::read_to_string(&ssh_log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert!(recorded_ssh.contains(&"BatchMode=yes".to_string()));
    assert!(recorded_ssh
        .last()
        .unwrap()
        .starts_with("cd '/nonexistent/remote/ssh_ws' && "));

    // Invalid backend config is caught by `would_refuse`.
    let bad_backend = ContainerBackend::exec("-bad-id", "/work");
    let bad_refusal = bad_backend.would_refuse("echo hi").await;
    assert!(bad_refusal.refused);
}

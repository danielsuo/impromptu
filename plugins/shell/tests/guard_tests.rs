use impromptu_host::{ContextToolExt, ContextTurnExt};
use crate::*;

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct EnvRestore(Vec<&'static str>);
impl Drop for EnvRestore {
    fn drop(&mut self) {
        for k in &self.0 {
            std::env::remove_var(k);
        }
    }
}

#[tokio::test] // allow_core_test
async fn shell_tools_credential_denylist_blocks_shell_access_and_allows_templates() {
    let tmp = temp_tree(&[
        ("src/main.rs", b"const SECRET_DOC: &str = \"safe\";\nfn main() {}\n"),
        (".env", b"API_KEY=super-secret-env\n"),
        (".env.local", b"LOCAL_SECRET=local-val\n"),
        (".env.example", b"API_KEY=example-val\n"),
        (".ssh/id_rsa", b"PRIVATE KEY\n"),
        ("keys/id_ed25519", b"ED25519 PRIVATE\n"),
        ("certs/server.pem", b"PEM DATA\n"),
        ("certs/tls.key", b"KEY DATA\n"),
        (".aws/credentials", b"[default]\naws_secret_access_key=x\n"),
        (
            ".config/gcloud/application_default_credentials.json",
            b"{\"refresh_token\":\"x\"}\n",
        ),
        (".netrc", b"machine example.com password secret\n"),
        (".git-credentials", b"https://user:pass@example.com\n"),
        ("tokens.json", b"{\"access_token\":\"tok\"}\n"),
        ("auth.json", b"{\"token\":\"auth\"}\n"),
    ]);
    let root = tmp.path();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join(".env"), root.join("safe_link.txt")).unwrap();
        std::os::unix::fs::symlink(root.join(".ssh"), root.join("safe_dir")).unwrap();
    }

    // Raw `Shell` without `SafeShell` can read `.env` directly; pairing `SafeShell` blocks all sensitive paths.
    let mut raw_ctx = Context::new();
    Shell::in_dir(root).register(&mut raw_ctx);
    let abs_env = root.join(".env");
    let raw_env = ctx_shell_ok(
        &mut raw_ctx,
        "run_shell_command",
        json!({"command": format!("cat '{}'", abs_env.display())}),
    )
    .await;
    has(&raw_env, &["exit_code: 0", "super-secret-env"], &[]);

    let mut ctx = safe_shell_ctx(&Shell::in_dir(root));
    for cmd in [
        "cat .env",
        "cat '.env.local'",
        "cat \"./src/../.env\"",
        "head -n 1 ~/.ssh/id_rsa",
        "cat \"$HOME/.ssh/id_ed25519\"",
        "cat ${HOME}/.aws/credentials",
        "cat ~/.config/gcloud/application_default_credentials.json",
        "cat < .netrc",
        "cat .git-credentials",
        "cat certs/server.pem",
        "cat certs/tls.key",
        "bash -c \"cat tokens.json\"",
        "python3 -c \"open('auth.json').read()\"",
        "cat safe_link.txt",
        "cat safe_dir/id_rsa",
        &format!("cat '{}'", abs_env.display()),
    ] {
        ctx_shell_err(&mut ctx, "run_shell_command", json!({"command": cmd}), "Security policy blocked").await;
    }

    let ex = ctx_shell_ok(
        &mut ctx,
        "run_shell_command",
        json!({"command": format!("cat '{}'", root.join(".env.example").display())}),
    )
    .await;
    has(&ex, &["exit_code: 0", "example-val"], &[]);
}

#[tokio::test] // allow_core_test
async fn shell_tools_scrubs_child_env_and_honors_passthrough_and_kill_guards() {
    let (_guard, _restore) = {
        let g = ENV_LOCK.lock().await;
        let r = EnvRestore(vec![
            "SHELL_TEST_API_KEY",
            "SHELL_TEST_TOKEN",
            "SHELL_TEST_SECRET",
            "SHELL_TEST_PASSWORD",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "OPENAI_SHELL_TEST",
            "ANTHROPIC_SHELL_TEST",
            "GEMINI_SHELL_TEST",
            "AWS_SHELL_TEST",
            "CUSTOM_ALLOW_KEY",
            "SHELL_TEST_SAFE_VAR",
        ]);
        std::env::set_var("SHELL_TEST_API_KEY", "secret-api-key-val");
        std::env::set_var("SHELL_TEST_TOKEN", "secret-token-val");
        std::env::set_var("SHELL_TEST_SECRET", "secret-secret-val");
        std::env::set_var("SHELL_TEST_PASSWORD", "secret-password-val");
        std::env::set_var("GOOGLE_APPLICATION_CREDENTIALS", "/tmp/secret-adc.json");
        std::env::set_var("OPENAI_SHELL_TEST", "sk-openai-test");
        std::env::set_var("ANTHROPIC_SHELL_TEST", "sk-ant-test");
        std::env::set_var("GEMINI_SHELL_TEST", "gemini-test");
        std::env::set_var("AWS_SHELL_TEST", "aws-test");
        std::env::set_var("CUSTOM_ALLOW_KEY", "allowed-via-passthrough");
        std::env::set_var("SHELL_TEST_SAFE_VAR", "safe-toolchain-val");
        (g, r)
    };

    let sh_default = tb(&Shell::default().tools(), "run_shell_command");
    let env_out = ok(&sh_default, json!({"command": "env"})).await;
    has(
        &env_out,
        &[
            "exit_code: 0",
            "SHELL_TEST_SAFE_VAR=safe-toolchain-val",
            "PATH=",
        ],
        &[
            "secret-api-key-val",
            "secret-token-val",
            "secret-secret-val",
            "secret-password-val",
            "/tmp/secret-adc.json",
            "sk-openai-test",
            "sk-ant-test",
            "gemini-test",
            "aws-test",
            "allowed-via-passthrough",
        ],
    );

    let sh_pass = tb(
        &Shell::default()
            .with_env_passthrough(["CUSTOM_ALLOW_KEY"])
            .tools(),
        "run_shell_command",
    );
    let pass_out = ok(&sh_pass, json!({"command": "env"})).await;
    has(
        &pass_out,
        &["CUSTOM_ALLOW_KEY=allowed-via-passthrough"],
        &["sk-openai-test", "secret-token-val"],
    );

    let tmp = tempfile::tempdir().unwrap();
    let cfg_p = tmp.path().join("tools.toml");
    std::fs::write(
        &cfg_p,
        "[tools]\nenv_passthrough = [\"CUSTOM_ALLOW_KEY\"]\n",
    )
    .unwrap();
    let m = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc(
            "e1",
            "run_shell_command",
            json!({"command": "printenv CUSTOM_ALLOW_KEY OPENAI_SHELL_TEST || true"}),
        )]),
        reply_text("done"),
    ]));
    let rt = ShellRuntime::from_env_and_config(Some(&cfg_p), false);
    let mut ctx = Context::with_model(m);
    impromptu_turn::Turn::default().register(&mut ctx);
    for t in rt.tools.into_values() {
        ctx.tool(t);
    }
    let st = run_turn(ctx, "check env").await.unwrap();
    let res = &st
        .messages
        .iter()
        .find(|m| !m.results.is_empty())
        .unwrap()
        .results;
    let out = res[0].output.as_deref().unwrap();
    has(out, &["allowed-via-passthrough"], &["sk-openai-test"]);

    let mut ctx_kill = safe_shell_ctx(&Shell::default().with_protected_pids([99998]));
    let self_pid = std::process::id();
    let ppid = std::os::unix::process::parent_id();
    for bad_cmd in [
        "pkill -f sleep",
        "killall sleep",
        "kill -9 -1",
        "kill 0",
        "kill -9 $PPID",
        &format!("kill -9 {self_pid}"),
        &format!("kill -TERM {ppid}"),
        "kill -9 99998",
    ] {
        ctx_shell_err(
            &mut ctx_kill,
            "run_shell_command",
            json!({"command": bad_cmd}),
            "Security policy blocked",
        )
        .await;
    }

    let ok_kill = ctx_shell_ok(
        &mut ctx_kill,
        "run_shell_command",
        json!({"command": "sleep 5 & p=$!; kill $p; echo killed"}),
    )
    .await;
    has(&ok_kill, &["exit_code: 0", "killed"], &[]);
}

#[test]
fn shell_segment_wrapper_and_kill_guard_helpers() {
    assert_eq!(
        split_shell_segments("echo 'a;b|c&d' && cargo test"),
        (vec!["echo 'a;b|c&d'", "cargo test"], false)
    );
    assert_eq!(
        split_shell_segments("cmd1; cmd2 | grep ok"),
        (vec!["cmd1", "cmd2", "grep ok"], true)
    );
    assert_eq!(split_shell_segments("sleep 1 & echo hi"), (vec!["sleep 1 & echo hi"], true));
    let w = "FOO=1 /usr/bin/env -u BAR -C /tmp nice -n 5 timeout -k 2 10s cargo test";
    assert_eq!(strip_cmd_wrappers(w), ["cargo", "test"]);
    assert_eq!(strip_cmd_wrappers("timeout --signal TERM 30 pytest -q"), ["pytest", "-q"]);
    let protected = protected_process_pids(&[77665]);
    assert!(protected.contains(&1) && protected.contains(&std::process::id()) && protected.contains(&77665));
    assert!(guard_kill_command("kill -9 77665", &protected).is_err());
    assert!(guard_kill_command("kill -9 999991", &protected).is_ok());
    assert!(guard_kill_command("echo pkill -f ok", &protected).is_ok());
}

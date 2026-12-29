use impromptu_core::tool::ContextToolExt;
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
            "IMP_TEST_ALLOW_TOKEN",
            "IMP_STORE_ADMIN_TOKEN",
            "IMP_STORE_AUTH_TOKEN",
            "IMP_STORE_SCOPE_TOKEN",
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
        std::env::set_var("IMP_TEST_ALLOW_TOKEN", "allowed-imp-glob-val");
        std::env::set_var("IMP_STORE_ADMIN_TOKEN", "never-leak-admin-val");
        std::env::set_var("IMP_STORE_AUTH_TOKEN", "never-leak-auth-val");
        std::env::set_var("IMP_STORE_SCOPE_TOKEN", "never-leak-scope-val");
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
            "allowed-imp-glob-val",
            "never-leak-admin-val",
            "never-leak-auth-val",
            "never-leak-scope-val",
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
        &[
            "sk-openai-test",
            "secret-token-val",
            "never-leak-admin-val",
            "never-leak-auth-val",
            "never-leak-scope-val",
        ],
    );

    // Wildcard and explicit passthrough must never leak store auth or scope tokens.
    for (pattern, expected) in [
        ("*", "CUSTOM_ALLOW_KEY=allowed-via-passthrough"),
        ("IMP_*", "IMP_TEST_ALLOW_TOKEN=allowed-imp-glob-val"),
        ("IMP_STORE_SCOPE_TOKEN", "SHELL_TEST_SAFE_VAR=safe-toolchain-val"),
    ] {
        let sh_wild = tb(
            &Shell::default().with_env_passthrough([pattern]).tools(),
            "run_shell_command",
        );
        let wild_out = ok(&sh_wild, json!({"command": "env"})).await;
        has(
            &wild_out,
            &[expected],
            &[
                "IMP_STORE_ADMIN_TOKEN=",
                "IMP_STORE_AUTH_TOKEN=",
                "IMP_STORE_SCOPE_TOKEN=",
                "never-leak-admin-val",
                "never-leak-auth-val",
                "never-leak-scope-val",
            ],
        );
    }

    let tmp = tempfile::tempdir().unwrap();
    let cfg_p = tmp.path().join("tools.toml");
    std::fs::write(
        &cfg_p,
        "[tools]\nenv_passthrough = [\"CUSTOM_ALLOW_KEY\"]\n\
         [[tools.tools]]\nname = \"inline_store_env\"\ndescription = \"inline\"\n\
         cmd = \"printf 'INLINE=%s|%s|%s|%s' \\\"${CUSTOM_ALLOW_KEY:-}\\\" \\\"${IMP_STORE_ADMIN_TOKEN:-}\\\" \\\"${IMP_STORE_AUTH_TOKEN:-}\\\" \\\"${IMP_STORE_SCOPE_TOKEN:-}\\\"\"\n",
    )
    .unwrap();
    let rt = ShellRuntime::from_env_and_config(Some(&cfg_p), false);
    let mut ctx = Context::new();
    for t in rt.tools.into_values() {
        ctx.tool(t);
    }
    let out = ctx_shell_ok(
        &mut ctx,
        "run_shell_command",
        json!({"command": "printenv CUSTOM_ALLOW_KEY OPENAI_SHELL_TEST || true"}),
    )
    .await;
    has(&out, &["allowed-via-passthrough"], &["sk-openai-test"]);
    // Inline tools run with `scrub_passthrough = None` and must still drop all 3 store tokens.
    let inline_out = ctx_shell_ok(&mut ctx, "inline_store_env", json!({})).await;
    has(
        &inline_out,
        &["INLINE=allowed-via-passthrough|||"],
        &[
            "never-leak-admin-val",
            "never-leak-auth-val",
            "never-leak-scope-val",
        ],
    );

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

#[test]
fn safe_shell_blocks_ansi_c_quoting_and_wrapper_bypasses() {
    use impromptu_shell::SafeShell;

    let allow_true_cargo = SafeShell::default().with_allow_prefixes(["true", "cargo"]);
    let deny_echo_rm = SafeShell::default().with_deny_prefixes(["echo", "rm"]);

    for evil in [
        // ANSI-C `$'...'` quoting bypasses (including `\\'`, `$$` parity, `\$`, `\c`, and `$(...)`).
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
        // Encoded command names via ANSI-C escapes, NUL truncation, and locale `$"..."`.
        r"$'\x72\x6d' -rf /tmp/x",
        r"$'\162\155' -rf /tmp/x",
        r"$'\562\555' -rf /tmp/x",
        r"$'\u0072\U0000006d' -rf /tmp/x",
        r"$'rm\x00ignored' -rf /tmp/x",
        r#"$"rm" -rf /tmp/x"#,
        r"rm&>out",
        // Unclosed ANSI-C and POSIX quotes fail closed for both allow and deny policies.
        r"true $'abc",
        r"true $'a\'",
        r"true $'a\\\'",
        r"true $'\c\'",
        r"true 'a\''",
        // Hardened wrapper-parser parity (migrated off `strip_cmd_wrappers`).
        r#"FOO="a cargo b" echo pwned"#,
        r#"FOO="$(true " cargo ")" rm -rf /tmp/x"#,
        r"FOO=$(true a b) rm -rf /tmp/x",
        r"env -S'echo\_pwned'",
        r"env -iS'rm\_-rf\_/tmp/x'",
        r"env --split=rm",
        r"env $'-\x53rm'",
        r"$'\x65nv' -S'rm'",
        r"env --argv0=cargo rm",
        // Minor deny-only wrapper edge cases.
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
        "$\\\n\"rm\" -rf /tmp/x",
        "true <\\\n(rm -rf /tmp/x)",
        "true # foo\\\necho pwned",
        "true a\\\\\necho pwned",
        "ti\\\nme FOO=1 rm",
        "FO\\\nO=1 rm",
        "true `true $\\\n'a\\''; echo pwned; true \\'`",
        // Abbreviated `nice` GNU long options.
        "nice --adj 5 rm",
        "nice --a 5 rm",
    ] {
        assert!(
            allow_true_cargo.would_refuse(evil).refused,
            "SafeShell allow_prefixes must block: {evil}"
        );
        assert!(
            deny_echo_rm.would_refuse(evil).refused,
            "SafeShell deny_prefixes must block: {evil}"
        );
    }

    // Allowlist-specific hardening (hijack env vars, path-qualified/bare wrappers, cargo/evil).
    for evil in [
        "PATH=/tmp/evil cargo test",
        "time PATH=/tmp/evil cargo test",
        r"env $'\x50ATH=/tmp/evil' cargo test",
        r#"env "LD_PRELOAD=/tmp/x.so" cargo test"#,
        "./env cargo test",
        "/tmp/evil/timeout 5 cargo test",
        "env",
        "env FOO=1",
        "time FOO=1",
        "timeout 5",
        "FOO=1>./out",
        r#"FOO="$(true '"')">./out"#,
        r#"FOO="`true '"'`">./out"#,
        "FOO=(a b)>./out",
        "PATH=(/tmp/evil) cargo test",
        "FOO[0]=a cargo test",
        "cargo/evil",
    ] {
        assert!(
            allow_true_cargo.would_refuse(evil).refused,
            "SafeShell allow_prefixes must block: {evil}"
        );
    }
    assert!(
        SafeShell::default()
            .with_deny_prefixes(["env"])
            .would_refuse("env")
            .refused
    );

    // Valid POSIX single quotes, ANSI-C strings, and benign wrapper forms remain allowed.
    let allow_echo_cargo = SafeShell::default()
        .with_allow_prefixes(["echo", "cargo", "cat /work/proj"])
        .with_deny_prefixes(["rm"]);
    for good in [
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
        r"FOO=$'a\'b' cargo test",
        "FOO=1",
        "time FOO=1 cargo test",
        "time -p FOO=1 cargo test",
        "timeout -vk 1 2 cargo test",
        "timeout -vk1 2 cargo test",
        "timeout --kill-after=1 2 cargo test",
        "env -uSOME_VAR cargo test",
        "cat /work/proj/file.txt",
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
    ] {
        let res = allow_echo_cargo.would_refuse(good);
        assert!(!res.refused, "expected '{good}' allowed, got: {:?}", res.reasons);
    }

    // Credential guard and workspace jail decode ANSI-C quotes, stay UTF-8-safe, and check `-C`.
    let tmp = temp_tree(&[(".env", b"SECRET=1\n"), ("ok.txt", b"ok\n")]);
    let root = tmp.path();
    let jailed = SafeShell::in_dir(root).with_workspace_jail(true);
    for evil in [
        r"cat $'.env'",
        r"cat $'\x2eenv'",
        r"cat $'\056env'",
        r"cat $'\u002eenv'",
        r"cat $'.env\x00.example'",
        r#"cat $".env""#,
        r#"bash -c "cat $'\x2eenv'""#,
        r"true $'a\''; cat .env; true \'",
        r"cat $'/etc/passwd'",
        r"cat $'\x2fetc/passwd'",
        "env -C/outside pwd",
        "env -iC/outside pwd",
        "env -ivC/outside pwd",
        "env -C.. pwd",
        "env -C../outside pwd",
        r"env -C$'\x2foutside' pwd",
        r"env $'-C/outside' pwd",
        "env --chdir=/outside pwd",
        "env -C.ssh ls",
        r#"bash -c "env -C/outside pwd""#,
        r#"bash -c "env $'-C/outside' pwd""#,
        "cat $\\\n'.env'",
        "cat $\\\n'\\x2eenv'",
        "env -C\\\n/outside pwd",
    ] {
        assert!(
            jailed.would_refuse(evil).refused,
            "jailed SafeShell must block: {evil}"
        );
    }
    for good in [
        "echo ${x:-café}",
        r"echo $'hello\nworld'",
        "env -C. pwd",
        &format!("env -C{} pwd", root.display()),
        "env -uC/outside pwd",
    ] {
        let res = jailed.would_refuse(good);
        assert!(!res.refused, "expected '{good}' allowed, got: {:?}", res.reasons);
    }
}

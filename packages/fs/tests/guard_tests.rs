use crate::*;

#[cfg(unix)]
#[tokio::test] // allow_core_test
async fn fs_tools_credential_denylist_blocks_sensitive_paths_and_allows_templates() {
    let tmp = temp_tree(&[
        ("src/main.rs", b"const SECRET_DOC: &str = \"safe\";\nfn main() {}\n"),
        (".env", b"API_KEY=super-secret-env\n"),
        (".env.local", b"LOCAL_SECRET=local-val\n"),
        (".env.example", b"API_KEY=replace-me\n"),
        (".env.template", b"TOKEN=replace-me\n"),
        (".ssh/id_rsa", b"PRIVATE KEY\n"),
        ("keys/id_ed25519", b"ED25519 PRIVATE\n"),
        ("keys/id_ed25519.pub", b"ssh-ed25519 AAAA public\n"),
        ("certs/server.pem", b"PEM DATA\n"),
        ("certs/tls.key", b"KEY DATA\n"),
        (".aws/credentials", b"[default]\naws_secret_access_key=x\n"),
        (".config/gcloud/application_default_credentials.json", b"{\"refresh_token\":\"x\"}\n"),
        (".netrc", b"machine example.com password secret\n"),
        (".git-credentials", b"https://user:pass@example.com\n"),
        ("tokens.json", b"{\"access_token\":\"tok\"}\n"),
        ("auth.json", b"{\"token\":\"auth\"}\n"),
    ]);
    let root = tmp.path();
    std::os::unix::fs::symlink(root.join(".env"), root.join("safe_link.txt")).unwrap();
    std::os::unix::fs::symlink(root.join(".ssh"), root.join("safe_dir")).unwrap();

    let mut ctx = safe_ctx(&Fs::in_dir(root));

    for p in [
        ".env",
        ".env.local",
        "src/../.env",
        ".ssh/id_rsa",
        "~/.ssh/id_rsa",
        "keys/id_ed25519",
        "certs/server.pem",
        "certs/tls.key",
        ".aws/credentials",
        "~/.aws/credentials",
        ".config/gcloud/application_default_credentials.json",
        "~/.config/gcloud/credentials.db",
        ".netrc",
        ".git-credentials",
        "tokens.json",
        "auth.json",
        "safe_link.txt",
        "safe_dir/id_rsa",
    ] {
        ctx_err(&mut ctx, "read_file", fp(p), "Security policy blocked").await;
        ctx_err(&mut ctx, "edit_file", json!({"file_path": p, "mode": "create", "new_string": "x"}), "Security policy blocked").await;
    }

    ctx_err(&mut ctx, "edit_file", json!({"file_path": ".env", "mode": "replace", "old_string": "API_KEY", "new_string": "X"}), "Security policy blocked").await;
    let mut unjailed = safe_ctx(&Fs::default());
    ctx_err(&mut unjailed, "read_file", fp("~/.ssh/id_rsa"), "Security policy blocked").await;
    ctx_err(&mut unjailed, "glob", pq("*", Some("~/.aws")), "Security policy blocked").await;

    assert!(ctx_ok(&mut ctx, "read_file", fp(".env.example")).await.contains("replace-me"));
    assert!(ctx_ok(&mut ctx, "read_file", fp(".env.template")).await.contains("replace-me"));
    assert!(ctx_ok(&mut ctx, "read_file", fp("keys/id_ed25519.pub")).await.contains("ssh-ed25519"));
    ctx_ok(&mut ctx, "edit_file", json!({"file_path": ".env.example", "mode": "replace", "old_string": "replace-me", "new_string": "example-val"})).await;
    assert!(std::fs::read_to_string(root.join(".env.example")).unwrap().contains("example-val"));

    let gl_all = ctx_ok(&mut ctx, "glob", pq("**/*", None)).await;
    has(
        &gl_all,
        &["src/main.rs", "keys/id_ed25519.pub"],
        &[".env", "tokens.json", "auth.json", "server.pem", "tls.key", "id_rsa"],
    );
    let gr_all = ctx_ok(&mut ctx, "grep", json!({"pattern": "SECRET|tok|PRIVATE|refresh_token|example-val"})).await;
    has(
        &gr_all,
        &["src/main.rs:1:const SECRET_DOC"],
        &["super-secret-env", "local-val", "refresh_token", "tokens.json"],
    );

    for bad_pat in [".env", ".env.*", "**/.env*", "*.pem", "**/*.key", "*id_rsa*", ".ssh/**", "tokens.json", "auth.json"] {
        ctx_err(&mut ctx, "glob", pq(bad_pat, None), "Security policy blocked").await;
    }
    for bad_path in [".env", ".ssh", ".aws", ".config/gcloud", "safe_link.txt", "safe_dir"] {
        ctx_err(&mut ctx, "glob", pq("**/*", Some(bad_path)), "Security policy blocked").await;
        ctx_err(&mut ctx, "grep", json!({"pattern": ".*", "path": bad_path}), "Security policy blocked").await;
    }

    // Watcher paired with SafeFs refuses credential paths; raw watcher without SafeFs allows them.
    let fs_root = Fs::in_dir(root);
    let raw_mgr = fs_root.watcher();
    assert!(raw_mgr.watch(".ssh", true, None).is_ok());
    let mgr = fs_root.watcher().with_policy(impromptu_fs::SafeFs::from_fs(&fs_root));
    let w_err = mgr.watch(".ssh", true, None).unwrap_err();
    assert!(w_err.contains("Security policy blocked"), "got: {w_err}");
}

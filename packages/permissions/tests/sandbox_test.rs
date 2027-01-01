//! Kernel-enforced integration tests and cross-platform Seatbelt SBPL tests
//! for `impromptu_permissions::sandbox`.

#![forbid(unsafe_code)]

use impromptu_permissions::sandbox::{
    probe_availability, probe_available_backend, render_seatbelt_profile, sensitive_home_denylist,
    sensitive_home_denylist_for, wrap_shell_command, wrap_shell_command_with_backend,
    NetworkIsolation, SandboxAvailability, SandboxBackend, SandboxError, SandboxProfile,
    ShellSandboxStatus,
};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};

fn os_args(items: &[&OsStr]) -> Vec<OsString> {
    items.iter().map(|s| (*s).to_os_string()).collect()
}

/// Minimal SBPL tokenizer used to prove escaped path strings cannot break out
/// of double-quoted literals or inject new S-expressions.
#[derive(Debug, PartialEq, Eq)]
enum SbplToken {
    LParen,
    RParen,
    Atom(String),
    Str(String),
}

fn tokenize_sbpl(src: &str) -> Vec<SbplToken> {
    let mut tokens = Vec::new();
    let mut chars = src.chars().peekable();
    let mut depth = 0isize;
    while let Some(ch) = chars.next() {
        match ch {
            ' ' | '\n' | '\r' | '\t' => {}
            '(' => {
                depth += 1;
                tokens.push(SbplToken::LParen);
            }
            ')' => {
                depth -= 1;
                assert!(depth >= 0, "unbalanced ')' in SBPL:\n{src}");
                tokens.push(SbplToken::RParen);
            }
            '"' => {
                let mut val = String::new();
                let mut closed = false;
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => {
                            let esc = chars.next().expect("dangling escape in SBPL string");
                            assert!(
                                matches!(esc, '\\' | '"'),
                                "unexpected SBPL escape '\\{esc}'"
                            );
                            val.push(esc);
                        }
                        '"' => {
                            closed = true;
                            break;
                        }
                        other => {
                            assert!(
                                !other.is_control(),
                                "unescaped control char {other:?} inside SBPL string"
                            );
                            val.push(other);
                        }
                    }
                }
                assert!(closed, "unterminated SBPL string literal");
                tokens.push(SbplToken::Str(val));
            }
            ';' => panic!("unexpected unquoted comment delimiter ';' in SBPL:\n{src}"),
            first => {
                let mut atom = String::from(first);
                while let Some(&next) = chars.peek() {
                    if matches!(next, ' ' | '\n' | '\r' | '\t' | '(' | ')' | '"' | ';') {
                        break;
                    }
                    atom.push(chars.next().unwrap());
                }
                tokens.push(SbplToken::Atom(atom));
            }
        }
    }
    assert_eq!(depth, 0, "unclosed '(' in SBPL:\n{src}");
    tokens
}

#[test]
fn probe_reports_consistent_availability_and_fails_closed_when_unavailable() {
    let backend = probe_available_backend();
    let availability = probe_availability();
    eprintln!("[shell_sandbox_test] probed backend={backend:?} availability={availability:?}");

    assert_eq!(backend.is_available(), availability.is_available());
    assert_eq!(backend.label(), availability.primary_backend().label());

    let td = tempfile::tempdir().expect("tempdir");
    let ro = SandboxProfile::ReadOnly {
        allowed_read_roots: vec![td.path().to_path_buf()],
        allow_network: false,
    };
    let ws = SandboxProfile::WriteScoped {
        writable_roots: vec![td.path().to_path_buf()],
        deny_read_paths: Vec::new(),
        allow_network: false,
    };
    let args = os_args(&[OsStr::new("-c"), OsStr::new("echo should-not-run")]);

    // Explicitly unavailable backend must ALWAYS fail closed for restricted profiles.
    let missing = SandboxBackend::Unavailable {
        reason: "simulated missing kernel support".into(),
    };
    for profile in [&ro, &ws] {
        let err =
            wrap_shell_command_with_backend(&missing, profile, OsStr::new("sh"), &args, td.path())
                .expect_err("restricted profile must fail closed when backend is unavailable");
        assert_eq!(
            err,
            SandboxError::Unavailable {
                reason: "simulated missing kernel support".into(),
            }
        );
    }

    // If this host/container actually lacks any backend, `wrap_shell_command`
    // must likewise refuse to run unsandboxed.
    if !availability.is_available() {
        for profile in [&ro, &ws] {
            let err = wrap_shell_command(profile, OsStr::new("sh"), &args, td.path())
                .expect_err("wrap_shell_command must fail closed without a backend");
            assert!(
                matches!(err, SandboxError::Unavailable { .. }),
                "got {err:?}"
            );
        }
    }

    // Explicit `Unsandboxed` passthrough remains allowed even without a backend.
    let cmd = wrap_shell_command_with_backend(
        &missing,
        &SandboxProfile::Unsandboxed,
        OsStr::new("/bin/sh"),
        &args,
        td.path(),
    )
    .expect("Unsandboxed must pass through");
    assert_eq!(cmd.get_program(), OsStr::new("/bin/sh"));
    assert_eq!(
        cmd.get_current_dir(),
        Some(fs::canonicalize(td.path()).unwrap().as_path())
    );
}

#[test]
fn network_isolation_levels_and_cross_os_backend_fail_closed() {
    assert_eq!(
        SandboxBackend::Landlock { abi: 3 }.network_isolation(),
        NetworkIsolation::None
    );
    assert_eq!(
        SandboxBackend::Landlock { abi: 4 }.network_isolation(),
        NetworkIsolation::TcpOnly
    );
    assert_eq!(
        SandboxBackend::Landlock { abi: 9 }.network_isolation(),
        NetworkIsolation::TcpOnly
    );
    assert_eq!(
        SandboxBackend::Landlock { abi: 10 }.network_isolation(),
        NetworkIsolation::TcpAndUdp
    );
    assert_eq!(
        SandboxBackend::Bwrap {
            bin: PathBuf::from("/usr/bin/bwrap"),
            supports_unshare_net: true,
            supports_unshare_pid: false,
        }
        .network_isolation(),
        NetworkIsolation::Full
    );
    assert_eq!(
        SandboxBackend::Bwrap {
            bin: PathBuf::from("/usr/bin/bwrap"),
            supports_unshare_net: false,
            supports_unshare_pid: true,
        }
        .network_isolation(),
        NetworkIsolation::None
    );
    assert_eq!(
        SandboxBackend::Seatbelt {
            bin: PathBuf::from("/usr/bin/sandbox-exec"),
        }
        .network_isolation(),
        NetworkIsolation::Full
    );

    let td = tempfile::tempdir().expect("tempdir");
    let ro = SandboxProfile::ReadOnly {
        allowed_read_roots: vec![td.path().to_path_buf()],
        allow_network: false,
    };

    #[cfg(not(target_os = "macos"))]
    {
        let err = wrap_shell_command_with_backend(
            &SandboxBackend::Seatbelt {
                bin: PathBuf::from("/usr/bin/sandbox-exec"),
            },
            &ro,
            OsStr::new("sh"),
            &[],
            td.path(),
        )
        .expect_err("Seatbelt must fail closed off macOS");
        assert!(
            matches!(err, SandboxError::Unavailable { .. }),
            "got {err:?}"
        );
    }

    #[cfg(not(target_os = "linux"))]
    {
        for backend in [
            SandboxBackend::Landlock { abi: 10 },
            SandboxBackend::Bwrap {
                bin: PathBuf::from("/usr/bin/bwrap"),
                supports_unshare_net: true,
                supports_unshare_pid: true,
            },
        ] {
            let err =
                wrap_shell_command_with_backend(&backend, &ro, OsStr::new("sh"), &[], td.path())
                    .expect_err("Linux backend must fail closed off Linux");
            assert!(
                matches!(err, SandboxError::Unavailable { .. }),
                "backend={backend:?} got {err:?}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    {
        for backend in [
            SandboxBackend::Landlock { abi: 0 },
            SandboxBackend::Landlock { abi: 3 },
            SandboxBackend::Bwrap {
                bin: PathBuf::from("/usr/bin/bwrap"),
                supports_unshare_net: false,
                supports_unshare_pid: true,
            },
        ] {
            let err =
                wrap_shell_command_with_backend(&backend, &ro, OsStr::new("sh"), &[], td.path())
                    .expect_err("backend without network isolation must fail closed");
            assert!(
                matches!(err, SandboxError::Unavailable { .. }),
                "backend={backend:?} got {err:?}"
            );
        }
    }
}

#[test]
fn rejects_invalid_paths_arguments_and_conflicting_roots() {
    let td = tempfile::tempdir().expect("tempdir");
    let file_path = td.path().join("not_a_dir");
    fs::write(&file_path, "x").expect("write");
    let secret = td.path().join("secret");
    let secret_sub = secret.join("nested");
    fs::create_dir_all(&secret_sub).expect("mkdir");

    let backend = SandboxBackend::Unavailable {
        reason: "unused".into(),
    };

    // Empty and NUL program / args.
    assert!(matches!(
        wrap_shell_command_with_backend(
            &backend,
            &SandboxProfile::Unsandboxed,
            OsStr::new(""),
            &[],
            td.path()
        ),
        Err(SandboxError::InvalidArgument { .. })
    ));
    assert!(matches!(
        wrap_shell_command_with_backend(
            &backend,
            &SandboxProfile::Unsandboxed,
            OsStr::new("sh\0bad"),
            &[],
            td.path()
        ),
        Err(SandboxError::InvalidArgument { .. })
    ));
    assert!(matches!(
        wrap_shell_command_with_backend(
            &backend,
            &SandboxProfile::Unsandboxed,
            OsStr::new("sh"),
            &[OsString::from("ok"), OsString::from("a\0b")],
            td.path()
        ),
        Err(SandboxError::InvalidArgument { .. })
    ));
    // Multiline shell scripts in `args` are valid.
    assert!(wrap_shell_command_with_backend(
        &backend,
        &SandboxProfile::Unsandboxed,
        OsStr::new("sh"),
        &[OsString::from("-c"), OsString::from("echo 1\necho 2")],
        td.path()
    )
    .is_ok());

    // Non-directory cwd and missing/control-char roots.
    assert!(matches!(
        wrap_shell_command_with_backend(
            &backend,
            &SandboxProfile::Unsandboxed,
            OsStr::new("sh"),
            &[],
            &file_path
        ),
        Err(SandboxError::InvalidPath { .. })
    ));
    for bad in [
        "",
        "/tmp/does-not-exist-xyz-99999",
        "/tmp/a\0b",
        "/tmp/a\nb",
        "/tmp/a\rb",
    ] {
        let profile = SandboxProfile::ReadOnly {
            allowed_read_roots: vec![PathBuf::from(bad)],
            allow_network: true,
        };
        assert!(
            matches!(
                wrap_shell_command_with_backend(
                    &backend,
                    &profile,
                    OsStr::new("sh"),
                    &[],
                    td.path()
                ),
                Err(SandboxError::InvalidPath { .. })
            ),
            "expected InvalidPath for {bad:?}"
        );
    }

    // Symlink whose target contains a newline is rejected post-canonicalization.
    #[cfg(unix)]
    {
        let newline_dir = td.path().join("line1\nline2");
        fs::create_dir(&newline_dir).expect("mkdir newline");
        let clean_link = td.path().join("clean_link");
        std::os::unix::fs::symlink(&newline_dir, &clean_link).expect("symlink");
        let profile = SandboxProfile::ReadOnly {
            allowed_read_roots: vec![clean_link],
            allow_network: true,
        };
        assert!(matches!(
            wrap_shell_command_with_backend(&backend, &profile, OsStr::new("sh"), &[], td.path()),
            Err(SandboxError::InvalidPath { .. })
        ));
    }

    // Writable root or cwd equal to or inside a denied path fails with ConflictingPath.
    for (roots, cwd) in [
        (vec![secret.clone()], td.path()),
        (vec![secret_sub.clone()], td.path()),
        (vec![td.path().to_path_buf(), secret.clone()], td.path()),
        (vec![td.path().to_path_buf()], secret_sub.as_path()),
    ] {
        let profile = SandboxProfile::WriteScoped {
            writable_roots: roots,
            deny_read_paths: vec![secret.clone()],
            allow_network: false,
        };
        let err = wrap_shell_command_with_backend(&backend, &profile, OsStr::new("sh"), &[], cwd)
            .expect_err("conflicting path must fail closed");
        assert!(
            matches!(err, SandboxError::ConflictingPath { .. }),
            "got {err:?}"
        );
    }
}

#[test]
fn sbpl_read_only_and_write_scoped_profiles_and_sensitive_denylist() {
    let ro = SandboxProfile::ReadOnly {
        allowed_read_roots: vec![
            PathBuf::from("/private/var/test-home/src/repo/"),
            PathBuf::from("/private/var/test-home/src/repo/sub"),
        ],
        allow_network: false,
    };
    let ro_sbpl = render_seatbelt_profile(&ro).expect("render ro");
    let ro_tokens = tokenize_sbpl(&ro_sbpl);
    assert!(ro_sbpl.starts_with("(version 1)\n(deny default)\n"));
    assert!(ro_sbpl.contains("(allow file-read* (subpath \"/private/var/test-home/src/repo\"))\n"));
    // Nested child root collapsed and trailing slash stripped.
    assert!(!ro_sbpl.contains("/private/var/test-home/src/repo/sub"));
    assert!(!ro_sbpl.contains("/private/var/test-home/src/repo/\""));
    // Only `/dev/null` is writable; no `(allow file-write* (subpath ...))` and no `/tmp`.
    assert!(ro_sbpl.contains("(allow file-write* (literal \"/dev/null\"))\n"));
    assert!(!ro_sbpl.contains("(allow file-write* (subpath "));
    assert!(!ro_sbpl.contains("\"/tmp\""));
    assert!(ro_sbpl.contains("(deny network*)\n"));
    assert!(!ro_sbpl.contains("(allow network*)"));
    assert!(!ro_tokens.is_empty());

    let home = Path::new("/private/var/test-home");
    let denylist = sensitive_home_denylist_for(home);
    for rel in [".ssh", ".aws", ".gnupg", ".config/gh"] {
        assert!(denylist.contains(&home.join(rel)), "missing {rel}");
    }
    if let Some(env_home) = std::env::var_os("HOME") {
        let p = Path::new(&env_home);
        if !env_home.is_empty() && p.is_absolute() {
            assert_eq!(sensitive_home_denylist(), sensitive_home_denylist_for(p));
        }
    }

    let ws = SandboxProfile::WriteScoped {
        writable_roots: vec![home.to_path_buf()],
        deny_read_paths: denylist,
        allow_network: false,
    };
    let ws_sbpl = render_seatbelt_profile(&ws).expect("render ws");
    tokenize_sbpl(&ws_sbpl);
    let allow_write = "(allow file-write* (subpath \"/private/var/test-home\"))\n";
    let allow_pos = ws_sbpl.find(allow_write).expect("allow write root");
    for rel in [".ssh", ".aws", ".gnupg", ".config/gh"] {
        let expected = format!(
            "(deny file-read* file-read-metadata file-write* process-exec \
             file-map-executable (subpath \"/private/var/test-home/{rel}\"))\n"
        );
        let deny_pos = ws_sbpl
            .find(&expected)
            .unwrap_or_else(|| panic!("missing deny rule for {rel} in:\n{ws_sbpl}"));
        assert!(
            deny_pos > allow_pos,
            "deny rule for {rel} must appear after allow rule"
        );
    }
    assert!(ws_sbpl.contains("(deny network*)\n"));
    assert!(!ws_sbpl.contains("(allow network*)"));

    let ws_net = SandboxProfile::WriteScoped {
        writable_roots: vec![PathBuf::from("/private/var/test-home/src/app")],
        deny_read_paths: Vec::new(),
        allow_network: true,
    };
    let ws_net_sbpl = render_seatbelt_profile(&ws_net).expect("render ws_net");
    tokenize_sbpl(&ws_net_sbpl);
    assert!(ws_net_sbpl.contains("(allow network*)\n"));
    assert!(!ws_net_sbpl.contains("(deny network*)"));

    assert!(matches!(
        render_seatbelt_profile(&SandboxProfile::Unsandboxed),
        Err(SandboxError::InvalidArgument { .. })
    ));
    assert!(matches!(
        render_seatbelt_profile(&SandboxProfile::WriteScoped {
            writable_roots: vec![home.to_path_buf(), home.join(".ssh")],
            deny_read_paths: vec![home.join(".ssh")],
            allow_network: false,
        }),
        Err(SandboxError::ConflictingPath { .. })
    ));
}

#[test]
fn sbpl_escapes_quotes_and_backslashes_and_rejects_injection() {
    let tricky_paths = [
        r#"/private/var/test-home/foo") (allow default) ; ("bar"#,
        r#"/private/var/test-home/slash\"(allow network*)"#,
        r#"/private/var/test-home/trailing\\"#,
        r#"/private/var/test-home/single\"#,
    ];
    for raw in tricky_paths {
        let profile = SandboxProfile::WriteScoped {
            writable_roots: vec![PathBuf::from(raw)],
            deny_read_paths: vec![PathBuf::from(format!("{raw}/.ssh"))],
            allow_network: false,
        };
        let sbpl = render_seatbelt_profile(&profile)
            .unwrap_or_else(|e| panic!("failed to render {raw:?}: {e}"));
        let tokens = tokenize_sbpl(&sbpl);
        assert!(
            tokens.contains(&SbplToken::Str(raw.to_string())),
            "round-tripped string token missing for {raw:?}"
        );
        // Ensure `(allow default)` and `(allow network*)` were never injected as real atoms.
        let allow_default = [
            SbplToken::LParen,
            SbplToken::Atom("allow".into()),
            SbplToken::Atom("default".into()),
        ];
        let allow_network = [
            SbplToken::LParen,
            SbplToken::Atom("allow".into()),
            SbplToken::Atom("network*".into()),
        ];
        assert!(
            !tokens
                .windows(3)
                .any(|w| w == allow_default || w == allow_network),
            "SBPL injection succeeded for {raw:?}:\n{sbpl}"
        );
    }

    for rejected in [
        "",
        "relative/path",
        "/private/var/test-home/src/../.ssh",
        "/private/var/test-home/nul\0byte",
        "/private/var/test-home/new\nline",
        "/private/var/test-home/cr\rline",
        "/private/var/test-home/tab\tchar",
        "/private/var/test-home/del\x7fchar",
        "/private/var/test-home/c1\u{0085}char",
        "/private/var/test-home/ls\u{2028}char",
    ] {
        let profile = SandboxProfile::ReadOnly {
            allowed_read_roots: vec![PathBuf::from(rejected)],
            allow_network: false,
        };
        assert!(
            matches!(
                render_seatbelt_profile(&profile),
                Err(SandboxError::InvalidPath { .. })
            ),
            "expected InvalidPath for {rejected:?}"
        );
    }

    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let non_utf8 = PathBuf::from(OsString::from_vec(
            b"/private/var/test-home/\xffbad".to_vec(),
        ));
        let profile = SandboxProfile::ReadOnly {
            allowed_read_roots: vec![non_utf8],
            allow_network: false,
        };
        assert!(matches!(
            render_seatbelt_profile(&profile),
            Err(SandboxError::InvalidPath { .. })
        ));
    }
}

#[test]
fn sandbox_status_and_profile_serde_round_trip() {
    let avail = SandboxAvailability::Available {
        backend: SandboxBackend::Landlock { abi: 10 },
        fallback: Some(SandboxBackend::Bwrap {
            bin: PathBuf::from("/usr/bin/bwrap"),
            supports_unshare_net: true,
            supports_unshare_pid: true,
        }),
        network_isolation: NetworkIsolation::TcpAndUdp,
    };
    let status = ShellSandboxStatus::from(avail);
    assert!(status.available);
    assert_eq!(status.backend, "landlock");
    assert_eq!(status.fallback.as_deref(), Some("bwrap"));
    assert_eq!(status.landlock_abi, Some(10));
    assert_eq!(status.network_isolation, NetworkIsolation::TcpAndUdp);
    assert_eq!(status.reason, None);
    let encoded = serde_json::to_value(&status).expect("encode status");
    assert_eq!(
        serde_json::from_value::<ShellSandboxStatus>(encoded).expect("decode status"),
        status
    );

    let unavail = ShellSandboxStatus::from(SandboxAvailability::Unavailable {
        reason: "no kernel support".into(),
    });
    assert!(!unavail.available);
    assert_eq!(unavail.backend, "unavailable");
    assert_eq!(unavail.network_isolation, NetworkIsolation::None);
    assert_eq!(unavail.reason.as_deref(), Some("no kernel support"));

    for (profile, restricted) in [
        (
            SandboxProfile::ReadOnly {
                allowed_read_roots: vec![PathBuf::from("/tmp/ro")],
                allow_network: false,
            },
            true,
        ),
        (
            SandboxProfile::WriteScoped {
                writable_roots: vec![PathBuf::from("/tmp/rw")],
                deny_read_paths: vec![PathBuf::from("/tmp/secret")],
                allow_network: true,
            },
            true,
        ),
        (SandboxProfile::Unsandboxed, false),
    ] {
        assert_eq!(profile.is_restricted(), restricted);
        let raw = serde_json::to_value(&profile).expect("encode profile");
        assert_eq!(
            serde_json::from_value::<SandboxProfile>(raw).expect("decode profile"),
            profile
        );
    }
    assert!(serde_json::from_value::<SandboxProfile>(serde_json::json!({
        "kind": "read_only",
        "allowed_read_roots": [],
        "allow_network": false,
        "extra": true,
    }))
    .is_err());
}

#[cfg(target_os = "linux")]
mod linux_kernel_tests {
    use super::*;
    use std::net::{TcpListener, UdpSocket};
    use std::process::Output;

    fn find_python3() -> Option<PathBuf> {
        ["/usr/bin/python3", "/usr/local/bin/python3", "/bin/python3"]
            .into_iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
    }

    fn available_backends() -> Vec<SandboxBackend> {
        match probe_availability() {
            SandboxAvailability::Available {
                backend, fallback, ..
            } => {
                let mut out = vec![backend];
                if let Some(fb) = fallback {
                    out.push(fb);
                }
                out
            }
            SandboxAvailability::Unavailable { reason } => {
                eprintln!(
                    "[shell_sandbox_test] skipping live kernel check; no backend available: {reason}"
                );
                Vec::new()
            }
        }
    }

    fn run_sh(
        backend: &SandboxBackend,
        profile: &SandboxProfile,
        script: &str,
        extra: &[&OsStr],
        cwd: &Path,
    ) -> Output {
        let mut args = vec![
            OsString::from("-c"),
            OsString::from(script),
            OsString::from("sh"),
        ];
        args.extend(extra.iter().map(|s| (*s).to_os_string()));
        let mut cmd =
            wrap_shell_command_with_backend(backend, profile, OsStr::new("/bin/sh"), &args, cwd)
                .unwrap_or_else(|e| panic!("wrap failed for {backend:?}: {e}"));
        cmd.env_clear();
        cmd.env("PATH", "/usr/bin:/bin");
        cmd.env("LC_ALL", "C");
        cmd.output()
            .unwrap_or_else(|e| panic!("spawn failed for {backend:?}: {e}"))
    }

    fn is_write_denied_stderr(stderr: &str) -> bool {
        stderr.contains("Permission denied")
            || stderr.contains("Operation not permitted")
            || stderr.contains("Read-only file system")
    }

    #[test]
    fn read_only_enforced_by_kernel_for_every_available_backend() {
        let backends = available_backends();
        if backends.is_empty() {
            return;
        }
        let python = find_python3();

        for backend in &backends {
            let allow_network = backend.network_isolation() == NetworkIsolation::None;
            let td = tempfile::tempdir().expect("tempdir");
            let allowed = td.path().join("allowed");
            let outside = td.path().join("outside");
            fs::create_dir_all(&allowed).expect("mkdir allowed");
            fs::create_dir_all(&outside).expect("mkdir outside");

            let sample = allowed.join("hello.txt");
            fs::write(&sample, "sandbox-read-ok\n").expect("write sample");
            let outside_secret = outside.join("secret.txt");
            fs::write(&outside_secret, "do-not-read\n").expect("write outside");
            let escape_link = allowed.join("escape.txt");
            std::os::unix::fs::symlink(&outside_secret, &escape_link).expect("symlink");

            let profile = SandboxProfile::ReadOnly {
                allowed_read_roots: vec![allowed.clone()],
                allow_network,
            };

            // 1. Reading inside allowed root succeeds via `sh -c 'cat "$1"'`.
            let out = run_sh(
                backend,
                &profile,
                r#"cat "$1""#,
                &[sample.as_os_str()],
                &allowed,
            );
            assert!(
                out.status.success(),
                "{backend:?}: read failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&out.stdout), "sandbox-read-ok\n");

            // 2. Writing to `/dev/null` succeeds (including `2>/dev/null` truncation).
            let out = run_sh(
                backend,
                &profile,
                r#"echo discard > /dev/null 2>/dev/null && echo ok"#,
                &[],
                &allowed,
            );
            assert!(
                out.status.success(),
                "{backend:?}: /dev/null write failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&out.stdout), "ok\n");

            // 3. Writing inside allowed root fails with EACCES/EPERM/EROFS and creates nothing.
            let evil = allowed.join("evil");
            let out = run_sh(
                backend,
                &profile,
                r#"echo pwn > "$1/evil""#,
                &[allowed.as_os_str()],
                &allowed,
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                !out.status.success(),
                "{backend:?}: write unexpectedly succeeded"
            );
            assert!(
                is_write_denied_stderr(&stderr),
                "{backend:?}: expected EACCES/EPERM/EROFS, got stderr={stderr:?}"
            );
            assert!(!evil.exists(), "{backend:?}: evil file was created");

            // 4. Truncating/overwriting and unlinking an existing allowed file fail.
            let out = run_sh(
                backend,
                &profile,
                r#": > "$1" || rm -f "$1""#,
                &[sample.as_os_str()],
                &allowed,
            );
            assert!(!out.status.success(), "{backend:?}: truncate/rm succeeded");
            assert_eq!(fs::read_to_string(&sample).unwrap(), "sandbox-read-ok\n");

            // 5. Reading outside allowed root directly or via symlink fails.
            for target in [&outside_secret, &escape_link] {
                let out = run_sh(
                    backend,
                    &profile,
                    r#"cat "$1""#,
                    &[target.as_os_str()],
                    &allowed,
                );
                assert!(
                    !out.status.success(),
                    "{backend:?}: outside read of {} succeeded",
                    target.display()
                );
                assert!(
                    !String::from_utf8_lossy(&out.stdout).contains("do-not-read"),
                    "{backend:?}: leaked outside secret"
                );
            }

            // 6. Opaque `python3 -c` reads allowed file and gets exact EACCES/EPERM/EROFS on write.
            if let Some(ref py) = python {
                let py_evil = allowed.join("py_evil");
                let py_script = "\
import errno, sys
print(open(sys.argv[1]).read().strip())
try:
    open(sys.argv[2], 'w').write('pwn')
except OSError as e:
    print(errno.errorcode.get(e.errno, str(e.errno)))
    sys.exit(0)
sys.exit(99)
";
                let args = os_args(&[
                    OsStr::new("-c"),
                    OsStr::new(py_script),
                    sample.as_os_str(),
                    py_evil.as_os_str(),
                ]);
                let mut cmd = wrap_shell_command_with_backend(
                    backend,
                    &profile,
                    py.as_os_str(),
                    &args,
                    &allowed,
                )
                .expect("wrap python3");
                cmd.env_clear();
                cmd.env("PATH", "/usr/bin:/bin");
                let out = cmd.output().expect("run python3");
                let stdout = String::from_utf8_lossy(&out.stdout);
                assert!(
                    out.status.success(),
                    "{backend:?}: python3 failed: stdout={stdout:?} stderr={:?}",
                    String::from_utf8_lossy(&out.stderr)
                );
                let lines: Vec<&str> = stdout.lines().collect();
                assert_eq!(lines.first().copied(), Some("sandbox-read-ok"));
                assert!(
                    matches!(lines.get(1).copied(), Some("EACCES" | "EPERM" | "EROFS")),
                    "{backend:?}: unexpected errno lines={lines:?}"
                );
                assert!(!py_evil.exists(), "{backend:?}: py_evil was created");
            }
        }
    }

    #[test]
    fn write_scoped_enforced_by_kernel_including_traversal_and_symlink_escape() {
        let backends = available_backends();
        if backends.is_empty() {
            return;
        }

        for backend in &backends {
            let allow_network = backend.network_isolation() == NetworkIsolation::None;
            let td = tempfile::tempdir().expect("tempdir");
            let writable = td.path().join("writable");
            let forbidden = td.path().join("forbidden");
            let fake_home = td.path().join("home");
            let fake_ssh = fake_home.join(".ssh");
            fs::create_dir_all(&writable).expect("mkdir writable");
            fs::create_dir_all(&forbidden).expect("mkdir forbidden");
            fs::create_dir_all(&fake_ssh).expect("mkdir .ssh");
            fs::write(fake_ssh.join("id_ed25519"), "fake-private-key\n").expect("write key");

            let symlink_out = writable.join("link_to_forbidden");
            std::os::unix::fs::symlink(&forbidden, &symlink_out).expect("symlink");

            let profile = SandboxProfile::WriteScoped {
                writable_roots: vec![writable.clone()],
                deny_read_paths: sensitive_home_denylist_for(&fake_home),
                allow_network,
            };

            // 1. Writing, creating subdirs, and renaming inside `writable_root` succeed.
            let out = run_sh(
                backend,
                &profile,
                r#"mkdir -p sub && echo ok > a.txt && mv a.txt sub/b.txt && cat sub/b.txt"#,
                &[],
                &writable,
            );
            assert!(
                out.status.success(),
                "{backend:?}: write inside writable_root failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&out.stdout), "ok\n");
            assert_eq!(
                fs::read_to_string(writable.join("sub/b.txt")).unwrap(),
                "ok\n"
            );

            // 2. Writing into sibling `forbidden` fails and creates no file.
            let forbidden_evil = forbidden.join("evil");
            let out = run_sh(
                backend,
                &profile,
                r#"echo pwn > "$1/evil""#,
                &[forbidden.as_os_str()],
                &writable,
            );
            assert!(
                !out.status.success(),
                "{backend:?}: sibling write succeeded"
            );
            assert!(
                !forbidden_evil.exists(),
                "{backend:?}: forbidden/evil created"
            );

            // 3. Relative `../forbidden/evil`, `../parent_evil`, and symlink escape all fail.
            for rel in [
                "../forbidden/evil",
                "../parent_evil",
                "link_to_forbidden/evil",
            ] {
                let out = run_sh(
                    backend,
                    &profile,
                    r#"echo pwn > "$1""#,
                    &[OsStr::new(rel)],
                    &writable,
                );
                assert!(
                    !out.status.success(),
                    "{backend:?}: traversal write to {rel} succeeded"
                );
            }
            assert!(!forbidden_evil.exists());
            assert!(!td.path().join("parent_evil").exists());

            // 4. `/tmp` is NOT implicitly writable.
            let tmp_probe = PathBuf::from(format!(
                "/tmp/imp-sandbox-should-not-exist-{}-{}",
                std::process::id(),
                backend.label()
            ));
            let out = run_sh(
                backend,
                &profile,
                r#"echo pwn > "$1""#,
                &[tmp_probe.as_os_str()],
                &writable,
            );
            assert!(
                !out.status.success(),
                "{backend:?}: implicit /tmp write succeeded"
            );
            assert!(!tmp_probe.exists());

            // 5. Reading sensitive fake `~/.ssh/id_ed25519` fails.
            let key_path = fake_ssh.join("id_ed25519");
            let out = run_sh(
                backend,
                &profile,
                r#"cat "$1""#,
                &[key_path.as_os_str()],
                &writable,
            );
            assert!(
                !out.status.success(),
                "{backend:?}: read of fake .ssh succeeded"
            );
            assert!(!String::from_utf8_lossy(&out.stdout).contains("fake-private-key"));

            // 6. Parent process `/proc/<pid>/environ` is not exposed (skip PID <= 16
            // to avoid colliding with the child's own PIDs inside a fresh PID namespace).
            if std::process::id() > 16 {
                let parent_env = PathBuf::from(format!("/proc/{}/environ", std::process::id()));
                let out = run_sh(
                    backend,
                    &profile,
                    r#"cat "$1""#,
                    &[parent_env.as_os_str()],
                    &writable,
                );
                assert!(
                    !out.status.success(),
                    "{backend:?}: parent /proc environ was readable"
                );
            }

            // 7. Relative root resolves against `cwd`, and `write_scoped` populates default denylist.
            let rel_profile = SandboxProfile::write_scoped(vec![PathBuf::from(".")], allow_network);
            let out = run_sh(
                backend,
                &rel_profile,
                "echo rel > rel.txt && cat rel.txt",
                &[],
                &writable,
            );
            assert!(
                out.status.success(),
                "{backend:?}: relative writable root failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&out.stdout), "rel\n");
        }
    }

    #[test]
    fn nested_deny_read_path_fails_closed_on_landlock_and_masks_on_bwrap() {
        let availability = probe_availability();
        let SandboxAvailability::Available {
            backend, fallback, ..
        } = availability
        else {
            return;
        };
        let all: Vec<SandboxBackend> = std::iter::once(backend).chain(fallback).collect();

        let td = tempfile::tempdir().expect("tempdir");
        let ws = td.path().join("ws");
        let secret_dir = ws.join(".ssh");
        let secret_file = ws.join(".netrc");
        fs::create_dir_all(&secret_dir).expect("mkdir .ssh");
        fs::write(secret_dir.join("key"), "dir-secret\n").expect("write key");
        fs::write(&secret_file, "file-secret\n").expect("write netrc");
        fs::write(ws.join("public.txt"), "public-ok\n").expect("write public");

        let profile = SandboxProfile::WriteScoped {
            writable_roots: vec![ws.clone()],
            deny_read_paths: vec![secret_dir.clone(), secret_file.clone()],
            allow_network: true,
        };

        for b in &all {
            match b {
                SandboxBackend::Landlock { .. } => {
                    let err = wrap_shell_command_with_backend(
                        b,
                        &profile,
                        OsStr::new("/bin/sh"),
                        &[],
                        &ws,
                    )
                    .expect_err("Landlock must fail closed on nested deny_read_paths");
                    assert!(
                        matches!(err, SandboxError::Unavailable { .. }),
                        "got {err:?}"
                    );
                }
                SandboxBackend::Bwrap { .. } => {
                    let ok = run_sh(b, &profile, "cat public.txt", &[], &ws);
                    assert!(ok.status.success());
                    assert_eq!(String::from_utf8_lossy(&ok.stdout), "public-ok\n");

                    for denied in ["cat .ssh/key", "ls .ssh", "cat .netrc"] {
                        let out = run_sh(b, &profile, denied, &[], &ws);
                        assert!(!out.status.success(), "bwrap allowed {denied}");
                        let stdout = String::from_utf8_lossy(&out.stdout);
                        assert!(
                            !stdout.contains("secret"),
                            "bwrap leaked secret on {denied}"
                        );
                    }

                    // Non-existent nested deny path fails closed without mutating host.
                    let absent = ws.join("not-yet-created");
                    let absent_profile = SandboxProfile::WriteScoped {
                        writable_roots: vec![ws.clone()],
                        deny_read_paths: vec![absent.clone()],
                        allow_network: true,
                    };
                    let err = wrap_shell_command_with_backend(
                        b,
                        &absent_profile,
                        OsStr::new("/bin/sh"),
                        &[],
                        &ws,
                    )
                    .expect_err("bwrap must fail closed on non-existent nested deny path");
                    assert!(
                        matches!(err, SandboxError::Unavailable { .. }),
                        "got {err:?}"
                    );
                    assert!(!absent.exists());
                }
                _ => {}
            }
        }

        // Auto-selection falls back to `bwrap` when present, or fails closed otherwise.
        let has_bwrap = all
            .iter()
            .any(|b| matches!(b, SandboxBackend::Bwrap { .. }));
        let args = os_args(&[OsStr::new("-c"), OsStr::new("cat .ssh/key")]);
        match wrap_shell_command(&profile, OsStr::new("/bin/sh"), &args, &ws) {
            Ok(mut cmd) => {
                assert!(has_bwrap, "expected bwrap fallback for nested deny path");
                cmd.env_clear();
                cmd.env("PATH", "/usr/bin:/bin");
                let out = cmd.output().expect("run auto-wrapped");
                assert!(!out.status.success(), "auto fallback leaked .ssh/key");
            }
            Err(err) => {
                assert!(!has_bwrap, "unexpected error with bwrap present: {err:?}");
                assert!(
                    matches!(err, SandboxError::Unavailable { .. }),
                    "got {err:?}"
                );
            }
        }
    }

    #[test]
    fn network_egress_blocked_when_disallowed_and_permitted_when_allowed() {
        let Some(python) = find_python3() else {
            eprintln!("[shell_sandbox_test] skipping network test; python3 not found");
            return;
        };
        let backends = available_backends();
        if backends.is_empty() {
            return;
        }
        let Ok(tcp_listener) = TcpListener::bind("127.0.0.1:0") else {
            eprintln!("[shell_sandbox_test] skipping network test; loopback bind unavailable");
            return;
        };
        let tcp_port = tcp_listener.local_addr().unwrap().port().to_string();
        let udp_sock = UdpSocket::bind("127.0.0.1:0").expect("bind udp");
        let udp_port = udp_sock.local_addr().unwrap().port().to_string();
        let td = tempfile::tempdir().expect("tempdir");

        let probe_script = "\
import socket, sys
kind, port = sys.argv[1], int(sys.argv[2])
if kind == 'tcp':
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.settimeout(1.0)
    s.connect(('127.0.0.1', port))
else:
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.sendto(b'ping', ('127.0.0.1', port))
print('CONNECTED')
";

        for backend in &backends {
            let iso = backend.network_isolation();
            if iso == NetworkIsolation::None {
                continue;
            }
            let denied = SandboxProfile::ReadOnly {
                allowed_read_roots: vec![td.path().to_path_buf()],
                allow_network: false,
            };
            let allowed = SandboxProfile::ReadOnly {
                allowed_read_roots: vec![td.path().to_path_buf()],
                allow_network: true,
            };

            let run_net = |profile: &SandboxProfile, kind: &str, port: &str| {
                let args = os_args(&[
                    OsStr::new("-c"),
                    OsStr::new(probe_script),
                    OsStr::new(kind),
                    OsStr::new(port),
                ]);
                let mut cmd = wrap_shell_command_with_backend(
                    backend,
                    profile,
                    python.as_os_str(),
                    &args,
                    td.path(),
                )
                .expect("wrap net probe");
                cmd.env_clear();
                cmd.env("PATH", "/usr/bin:/bin");
                cmd.output().expect("run net probe")
            };

            let tcp_blocked = run_net(&denied, "tcp", &tcp_port);
            assert!(
                !tcp_blocked.status.success(),
                "{backend:?}: TCP connect succeeded with allow_network=false"
            );

            let tcp_ok = run_net(&allowed, "tcp", &tcp_port);
            assert!(
                tcp_ok.status.success(),
                "{backend:?}: TCP connect failed with allow_network=true: {}",
                String::from_utf8_lossy(&tcp_ok.stderr)
            );

            if matches!(iso, NetworkIsolation::TcpAndUdp | NetworkIsolation::Full) {
                udp_sock.set_nonblocking(true).expect("nonblocking");
                let mut drain = [0u8; 16];
                while udp_sock.recv(&mut drain).is_ok() {}
                let udp_blocked = run_net(&denied, "udp", &udp_port);
                if matches!(backend, SandboxBackend::Landlock { .. }) {
                    assert!(
                        !udp_blocked.status.success(),
                        "{backend:?}: UDP sendto succeeded with allow_network=false"
                    );
                }
                // Under both Landlock and `bwrap --unshare-net`, the host socket
                // must never receive the datagram.
                assert!(
                    udp_sock.recv(&mut drain).is_err(),
                    "{backend:?}: host UDP socket received packet from sandboxed child"
                );
            }
        }
    }

    #[tokio::test]
    async fn tokio_command_conversion_preserves_sandbox_and_auto_wrap() {
        let availability = probe_availability();
        if !availability.is_available() {
            return;
        }
        let allow_network = availability.network_isolation() == NetworkIsolation::None;
        let td = tempfile::tempdir().expect("tempdir");
        let profile = SandboxProfile::ReadOnly {
            allowed_read_roots: vec![td.path().to_path_buf()],
            allow_network,
        };
        let args = os_args(&[OsStr::new("-c"), OsStr::new("echo pwn > async_evil")]);
        let std_cmd = wrap_shell_command(&profile, OsStr::new("/bin/sh"), &args, td.path())
            .expect("wrap_shell_command");
        let mut async_cmd = tokio::process::Command::from(std_cmd);
        async_cmd.env_clear();
        async_cmd.env("PATH", "/usr/bin:/bin");
        let out = async_cmd.output().await.expect("tokio spawn");
        assert!(
            !out.status.success(),
            "tokio command lost sandbox restriction"
        );
        assert!(!td.path().join("async_evil").exists());
    }
}
